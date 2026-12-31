use crate::*;

use clap::{ArgMatches, Command};
use std::path::PathBuf;

// The recording selector lives with the `recording` tools, which use it
// for `check --recording`; MCP and the viewer reach it through here.
pub(crate) use crate::parquet_tools::select::{
    self as recording_selector, describe_candidates, describe_candidates_at, render_labels,
    shell_word, RecordingSelector, SelectError, SelectorSyntax,
};

pub mod anomaly_detection;
pub(crate) mod clock;
pub mod correlation;
mod describe_metrics;
mod install;
mod link;
pub(crate) mod sampler_health;
mod server;
mod window;

use chrono::{DateTime, Utc};
use metriken_query::{MetricsSource, QueryResult};

/// One opened recording, plus what the opener learned about the archive it
/// came out of.
///
/// More than a reader because two callers need more than a reader and cannot
/// get it back cheaply: the stdio server keys its reader cache on WHICH
/// recording a selector resolved to, and `describe-recording` has to describe
/// the archive rather than the arm when no arm holds data. Both facts are
/// known during the open; re-deriving either meant opening the archive a
/// second time.
pub(crate) struct Opened {
    /// The chosen recording's own labels (empty for a plain parquet file).
    pub labels: std::collections::BTreeMap<String, String>,
    pub reader: std::sync::Arc<dyn metriken_query::MetricsSource>,
    /// Every recording in the archive, populated ONLY when the reader is the
    /// first arm handed back by default because the archive holds more than
    /// one recording, all of them rowless, and no selector was given.
    ///
    /// That is the one `Ok` case where the reader misrepresents the file:
    /// `describe-recording` would otherwise print arm 0's metadata as though
    /// the archive held a single recording, saying nothing about the other
    /// arms or about the fact that nothing was captured at all.
    pub all_empty_recordings: Vec<std::collections::BTreeMap<String, String>>,
    /// Whether the reader is over a Rezolus agent's recording, by
    /// [`is_rezolus_recording`]; for a combined reader, whether every joined
    /// recording is. The recording's `source` alone cannot answer it: that
    /// can be the endpoint name the caller chose.
    pub rezolus_native: bool,
    /// The recordings joined into `reader`, when the archive holds several of
    /// one run and no selector named one (`viewer::opens_combined`): every
    /// series carries its recording's labels. Empty otherwise.
    pub combined: Vec<std::collections::BTreeMap<String, String>>,
    /// Each of `combined`'s position in the archive (`--ab baseline=N`).
    pub combined_positions: Vec<usize>,
    /// The known errata that apply to the recording, or for a combined reader
    /// to each joined recording, by that recording's agent version. Only
    /// recordings with at least one finding are listed.
    pub errata: Vec<RecordingErrata>,
    /// The sampler health of the recording, or of each joined recording,
    /// from its `sampler_status` metadata; a recording without one is not
    /// listed.
    pub health: Vec<sampler_health::RecordingHealth>,
    /// The recording, or each joined recording, with the archive sources it
    /// is read from, for `describe-recording`'s clock section.
    pub clock: Vec<clock::RecordingSources>,
}

/// The errata ([`dashboard::errata`]) that apply to one recording.
#[derive(Clone, Debug)]
pub(crate) struct RecordingErrata {
    /// The recording's labels; empty for the only recording of a file.
    pub labels: std::collections::BTreeMap<String, String>,
    pub findings: Vec<::dashboard::errata::Finding>,
}

/// The errata that apply to `reader`, by its `version` metadata and the
/// metrics it holds; `None` when there are none. `rezolus_native` is
/// [`is_rezolus_recording`]: another producer's `version` is not a Rezolus
/// agent version, so such a recording is read as having none. That includes
/// an agent's recording the check does not recognize (a `source` set to
/// another name, no `sampler_status` and none of `REZOLUS_SELF_ANCHORS`, as
/// in a filtered recording), which is then reported as possibly affected
/// rather than by its version.
pub(crate) fn errata_of(
    labels: &std::collections::BTreeMap<String, String>,
    reader: &dyn metriken_query::MetricsSource,
    rezolus_native: bool,
) -> Option<RecordingErrata> {
    let names: std::collections::HashSet<String> = reader
        .counter_names()
        .into_iter()
        .chain(reader.gauge_names())
        .chain(reader.histogram_names())
        .chain(reader.gauge_histogram_names())
        .collect();
    let version = if rezolus_native {
        reader.version()
    } else {
        String::new()
    };
    let findings = ::dashboard::errata::applicable(&version, |m| names.contains(m));
    (!findings.is_empty()).then(|| RecordingErrata {
        labels: labels.clone(),
        findings,
    })
}

/// `describe-recording`'s errata section, or an empty string when there are
/// none. With more than one recording, each entry names its recording.
pub(crate) fn format_errata(errata: &[RecordingErrata], combined: bool) -> String {
    if errata.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n\nKnown Errata\n============\n");
    for rec in errata {
        for f in &rec.findings {
            let metrics = f.present.join(", ");
            if combined {
                out.push_str(&format!(
                    "- [{}] {metrics}: {}\n",
                    render_labels(&rec.labels),
                    f.describe()
                ));
            } else {
                out.push_str(&format!("- {metrics}: {}\n", f.describe()));
            }
        }
    }
    out.truncate(out.trim_end().len());
    out
}

/// Whether `reader` is a Rezolus agent's recording, by the rule both viewers
/// use to classify a source (`dashboard::source_kind::classify_sources`): a
/// recording with identity layers by its `__producer__`; one without by a
/// `source` of `rezolus` or by the agent's self-telemetry metric names
/// (`REZOLUS_SELF_ANCHORS`), which a recording made with a user-chosen
/// `source` (`record --endpoint url,source=redis` before identity layers)
/// still carries. A Prometheus scrape, another producer's stream and an
/// upgraded foreign parquet are none of these. The viewers' template step is
/// left out: no recording is classed as a service here.
fn is_rezolus_recording(reader: &dyn metriken_query::MetricsSource) -> bool {
    ::dashboard::source_kind::is_rezolus_recording(reader)
}

impl Opened {
    /// What the analysis layer should trust this recording's metric names to
    /// mean. See `analysis::extract::Provenance`.
    pub(crate) fn provenance(&self) -> crate::analysis::extract::Provenance {
        if self.rezolus_native {
            crate::analysis::extract::Provenance::RezolusAgent
        } else {
            crate::analysis::extract::Provenance::FromMetadata
        }
    }
}

/// Why opening a recording did not yield exactly one reader.
///
/// A typed error rather than a string because `describe-recording` renders
/// the "several recordings, pick one" case as its ANSWER, in its own words,
/// while every analysis tool renders it as a failure. Both need the candidate
/// list, and it exists only inside the open.
#[derive(Debug)]
pub(crate) enum OpenError {
    /// A multi-recording archive with no selector: the caller must choose.
    /// Carries the message the analysis tools print AND the candidates, so a
    /// caller wanting to say something else about them need not reopen the
    /// archive to find out what they are.
    NeedsSelection {
        message: String,
        candidates: Vec<std::collections::BTreeMap<String, String>>,
        /// Each candidate's position in the archive (`--ab baseline=N`).
        positions: Vec<usize>,
    },
    Other(Box<dyn std::error::Error>),
}

impl OpenError {
    fn other(message: String) -> Self {
        OpenError::Other(message.into())
    }
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::NeedsSelection { message, .. } => write!(f, "{message}"),
            OpenError::Other(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for OpenError {}

/// Open a recording as a query source, selecting ONE recording out of a
/// multi-recording `.rez` archive.
///
/// Dispatch is by content, not extension: a `.rez` container (v2 tar or v3
/// SQLite — `RezReader` sorts out which internally) goes to `RezReader`,
/// anything else to `ParquetReader`.
///
/// `selector` must name exactly one recording. None or several is an error,
/// never a first match and never a default: the analysis tools read one
/// recording at a time, and quietly answering from one arm of an A/B while
/// presenting it as the archive's answer is the failure this exists to
/// prevent.
///
/// `pool` is shared so the stdio server and the one-shot CLI use one budget.
///
/// `syntax` is the front end this call's messages will be read by: the same
/// selector is `--recording k=v` to the CLI and a `recording` JSON object to
/// an MCP client, and a message that offers the wrong one cannot be acted on.
///
/// An archive of several recordings of one run (`viewer::opens_combined`)
/// with no selector is read combined, as the viewer opens it: every
/// recording joined, each series under its recording's labels.
pub(crate) fn open_source_with_pool(
    file: &std::path::Path,
    pool: std::sync::Arc<metriken_storage::BufferPool>,
    selector: &RecordingSelector,
    syntax: SelectorSyntax,
) -> Result<std::sync::Arc<dyn metriken_query::MetricsSource>, Box<dyn std::error::Error>> {
    open_source_with_pool_labeled(file, pool, selector, syntax, true)
        .map(|opened| opened.reader)
        .map_err(Into::into)
}

/// As `open_source_with_pool`, but reporting everything the open learned —
/// see [`Opened`] and [`OpenError`].
///
/// The stdio server caches readers, and a cache keyed by the selector text
/// would hold a second copy of the archive for every selector spelling that
/// names the same arm (`source=redis` and `host=web-01 source=redis` are the
/// same recording). Only the resolver knows which recording a selector landed
/// on, so it is the only place that can say — hence the richer return value
/// rather than a second, guessing, resolution at the call site.
///
/// `combined_ok`: with no selector, an archive of several recordings of one
/// run is opened combined ([`Opened::combined`]) rather than refused. A
/// comparison (recordings carrying `arm`) is refused
/// either way. `extract-features`, whose record describes one recording,
/// passes false.
pub(crate) fn open_source_with_pool_labeled(
    file: &std::path::Path,
    pool: std::sync::Arc<metriken_storage::BufferPool>,
    selector: &RecordingSelector,
    syntax: SelectorSyntax,
    combined_ok: bool,
) -> Result<Opened, OpenError> {
    // Ahead of the open, and HERE rather than in each front end, so a typo'd
    // path is diagnosed the same way wherever it was typed. The stdio server
    // used to carry this check itself while the CLI had none, so the same
    // mistake read as "Recording file not found: x.rez" to an agent and as
    // "Failed to load recording: No such file or directory (os error 2)" to a
    // shell caller.
    if !file.exists() {
        return Err(OpenError::other(format!(
            "Recording file not found: {}",
            file.display()
        )));
    }
    // A recording is a dendro archive; one an earlier release wrote is
    // refused with the command that converts it.
    ::rez::container::require_dendro(file, env!("CARGO_BIN_NAME")).map_err(OpenError::other)?;

    // Open the recordings ONCE and build the reader from the one that was
    // selected.
    //
    // `open_with_pool` would flatten them into one view instead, which
    // answers each query from every recording. The analysis tools would then
    // fold two arms' series into one record (`sum(irate(x[1m]))` adds both),
    // on the shape `record --endpoint a --endpoint b -o out.dendro` produces.
    // So the recording is chosen here, where both the selection and any
    // failure to select reach the caller.
    //
    // Selecting via a second open cost a measured 2x on every invocation —
    // neither container's probe is catalog-only (v3 reads a segment per table,
    // tar reads the whole archive into memory). Consuming the recordings we
    // already have avoids that. The only field this loses versus
    // `open_with_pool` is `filename`, which nothing under `src/mcp/` reads.
    let mut recordings =
        crate::rez_reader::RezReader::open_recordings(file, pool).map_err(OpenError::Other)?;
    if recordings.is_empty() {
        return Err(OpenError::other(format!(
            "{} holds no recordings",
            file.display()
        )));
    }

    // Only recordings that hold tables are candidates. An arm that produced no
    // rows cannot be what the caller meant, and excluding it keeps a run where
    // one endpoint never reported from needing a selector at all.
    //
    // The candidate's index into `recordings` is carried alongside its labels
    // rather than recovered afterwards by matching labels: two recordings may
    // legitimately share a label set (the recorder warns but permits it), and
    // if the duplicate is an EMPTY arm it is not a candidate at all, so a
    // label lookup over the full list could land on it and hand back a reader
    // with no data. Nothing here removes from `recordings` before the index is
    // used, so the indices stay valid.
    //
    // `candidates` is then BOTH the set `resolve` chooses from and the `all`
    // that `describe_candidates` computes uniqueness against. That has to stay
    // one set: a listing built over a wider universe would qualify selectors
    // against recordings this call would never pick, and one built over a
    // narrower universe would advertise a selector that resolves as ambiguous
    // when it is pasted back.
    let candidate_idx: Vec<usize> = recordings
        .iter()
        .enumerate()
        .filter(|(_, (_, r))| !r.is_empty())
        .map(|(i, _)| i)
        .collect();
    let candidates: Vec<std::collections::BTreeMap<String, String>> = candidate_idx
        .iter()
        .map(|&i| recordings[i].0.clone())
        .collect();
    let all_empty = candidates.is_empty();
    if all_empty && selector.is_empty() {
        // Every arm is empty and the caller named none of them. Opening the
        // first reports an empty recording, which is a truer answer than an
        // error about choosing between recordings that all hold nothing.
        //
        // The other arms' labels ride along (only when there ARE others) so a
        // caller describing the FILE can say the archive holds several
        // recordings and none of them captured anything, rather than
        // reporting arm 0 as if it were the whole recording.
        let all_empty_recordings = if recordings.len() > 1 {
            recordings.iter().map(|(l, _)| l.clone()).collect()
        } else {
            Vec::new()
        };
        let (labels, reader) = recordings.swap_remove(0);
        let rezolus_native = is_rezolus_recording(&reader);
        let errata = errata_of(&labels, &reader, rezolus_native)
            .into_iter()
            .collect();
        let health = sampler_health::health_of(0, &labels, &reader)
            .into_iter()
            .collect();
        let clock = vec![clock::sources_of(String::new(), &reader)];
        return Ok(Opened {
            labels,
            reader: std::sync::Arc::new(reader),
            all_empty_recordings,
            rezolus_native,
            combined: Vec::new(),
            combined_positions: Vec::new(),
            errata,
            health,
            clock,
        });
    }

    // Several recordings with data, of one run, and no selector: read them
    // together, as the viewer opens them.
    if combined_ok
        && selector.is_empty()
        && candidates.len() > 1
        && crate::viewer::opens_combined(&recordings, false)
    {
        let filename = recordings.first().and_then(|(_, r)| {
            use metriken_query::MetricsSource;
            r.filename()
        });
        let rezolus_native = recordings.iter().all(|(_, r)| is_rezolus_recording(r));
        let errata = recordings
            .iter()
            .filter_map(|(l, r)| errata_of(l, r, is_rezolus_recording(r)))
            .collect();
        // The recordings read together, matched by position: two can carry
        // identical labels.
        let health = candidate_idx
            .iter()
            .filter_map(|&i| {
                let (l, r) = &recordings[i];
                let mut health = sampler_health::health_of(i, l, r)?;
                health.name = sampler_health::recording_name(l, i, &candidates);
                Some(health)
            })
            .collect();
        let clock = candidate_idx
            .iter()
            .map(|&i| {
                let (l, r) = &recordings[i];
                clock::sources_of(sampler_health::recording_name(l, i, &candidates), r)
            })
            .collect();
        let (reader, _) = crate::rez_reader::RezReader::combine(recordings, filename);
        return Ok(Opened {
            labels: std::collections::BTreeMap::new(),
            reader: std::sync::Arc::new(reader),
            all_empty_recordings: Vec::new(),
            rezolus_native,
            combined: candidates,
            combined_positions: candidate_idx,
            errata,
            health,
            clock,
        });
    }

    // With every arm empty there is nothing to prefer, so the selector is
    // resolved against ALL of them: a caller that named `source=valkey` gets
    // the valkey reader — empty, but the one it asked about — instead of the
    // first arm wearing valkey's name in every downstream report, since
    // `RezReader` carries the recording's own metadata into
    // `describe-recording` and `extract-features`. Falling through to
    // `swap_remove(0)` here would be exactly the "returned a recording the
    // selector did not name" failure this function refuses everywhere else.
    let (universe_idx, universe) = if all_empty {
        (
            (0..recordings.len()).collect::<Vec<usize>>(),
            recordings
                .iter()
                .map(|(l, _)| l.clone())
                .collect::<Vec<_>>(),
        )
    } else {
        (candidate_idx, candidates)
    };
    // What the listing under an error is a listing OF. Only says "with data"
    // when that is what was filtered on.
    let listing_lead = if all_empty {
        "It holds:"
    } else {
        "Recordings with data:"
    };

    let chosen = match selector.resolve(&universe) {
        Ok(i) => universe_idx[i],
        Err(SelectError::NoMatch) => {
            // The named recording may exist and have been excluded for holding
            // no rows. "No recording matches" would then be false in the way
            // that matters: an agent reports the endpoint was never captured,
            // when it was captured and produced nothing — itself the finding.
            let named_but_empty: Vec<String> = recordings
                .iter()
                .enumerate()
                .filter(|(i, (l, _))| !universe_idx.contains(i) && selector.matches(l))
                .map(|(_, (l, _))| render_labels(l))
                .collect();
            let lead = if named_but_empty.is_empty() {
                format!(
                    "no recording in {} matches {}",
                    file.display(),
                    selector.render(syntax)
                )
            } else {
                format!(
                    "{} names {} in {}, which was recorded but produced no rows, so it \
                     holds nothing to analyze",
                    selector.render(syntax),
                    named_but_empty.join("; "),
                    file.display()
                )
            };
            return Err(OpenError::other(format!(
                "{lead}. {listing_lead}\n{}",
                describe_candidates_at(
                    &universe,
                    &universe_idx,
                    &[],
                    syntax,
                    env!("CARGO_BIN_NAME"),
                    false
                )
            )));
        }
        Err(SelectError::Ambiguous(hits)) => {
            // `hits` are HIGHLIGHTED, not passed as the candidate list:
            // uniqueness must be computed against every candidate, not just
            // the matched subset, or the listing advertises selectors that are
            // unique among the ones being shown and ambiguous against the rest.
            let lead = if selector.is_empty() {
                // Only reachable when some arm has data, so `hits` counts the
                // recordings WITH DATA — which is not the same as how many the
                // archive holds, and saying "holds 3 recordings" of a 3-arm
                // file with one dead arm would be wrong.
                format!(
                    "{} holds {} recordings with data (a multi-host or A/B archive), and \
                     the analysis tools read one at a time. Pick one:",
                    file.display(),
                    hits.len()
                )
            } else {
                format!(
                    "{} matches {} recordings in {}; add labels until it names one:",
                    selector.render(syntax),
                    hits.len(),
                    file.display()
                )
            };
            let message = format!(
                "{lead}\n{}",
                describe_candidates_at(
                    &universe,
                    &universe_idx,
                    &hits,
                    syntax,
                    env!("CARGO_BIN_NAME"),
                    false
                )
            );
            // Only the NO-SELECTOR case is `NeedsSelection`: it is the one a
            // caller may legitimately render as something other than a
            // failure (`describe-recording` answers with the listing). A
            // selector that was given and still matched several is a failed
            // request, and every caller reports it as one.
            return Err(if selector.is_empty() {
                OpenError::NeedsSelection {
                    message,
                    candidates: universe,
                    positions: universe_idx,
                }
            } else {
                OpenError::other(message)
            });
        }
    };

    let (labels, reader) = recordings.swap_remove(chosen);
    let rezolus_native = is_rezolus_recording(&reader);
    let errata = errata_of(&labels, &reader, rezolus_native)
        .into_iter()
        .collect();
    let health = sampler_health::health_of(chosen, &labels, &reader)
        .into_iter()
        .collect();
    let clock = vec![clock::sources_of(String::new(), &reader)];
    Ok(Opened {
        labels,
        reader: std::sync::Arc::new(reader),
        all_empty_recordings: Vec::new(),
        rezolus_native,
        combined: Vec::new(),
        combined_positions: Vec::new(),
        errata,
        health,
        clock,
    })
}

/// Open with a selector and a fresh pool — the one-shot CLI path, so every
/// message it produces is spelled as the `--recording` flag the caller typed.
pub(crate) fn open_source_selected(
    file: &std::path::Path,
    selector: &RecordingSelector,
) -> Result<std::sync::Arc<dyn metriken_query::MetricsSource>, Box<dyn std::error::Error>> {
    open_source_with_pool(
        file,
        metriken_storage::BufferPool::new(256 * 1024 * 1024),
        selector,
        SelectorSyntax::Flag("--recording"),
    )
}

/// As `open_source_selected`, but keeping everything the open learned — for
/// the callers that describe the archive rather than just query the reader.
/// `combined_ok` as for [`open_source_with_pool_labeled`].
pub(crate) fn open_selected_labeled(
    file: &std::path::Path,
    selector: &RecordingSelector,
    syntax: SelectorSyntax,
    combined_ok: bool,
) -> Result<Opened, OpenError> {
    open_source_with_pool_labeled(
        file,
        metriken_storage::BufferPool::new(256 * 1024 * 1024),
        selector,
        syntax,
        combined_ok,
    )
}

/// Open with no selector at all — test fixtures and `analysis::extract`'s
/// golden fixtures, which build single-recording archives.
///
/// `#[cfg(test)]` on purpose, now that every CLI path passes the caller's
/// `--recording` through: production code opening a `.rez` has to say what it
/// did with the selector, and this signature has nowhere to say it. Reaching
/// for it from a real code path would silently reintroduce exactly the
/// "answered from an arm nobody chose" failure the selector exists to
/// prevent, so the compiler refuses instead.
#[cfg(test)]
pub(crate) fn open_source(
    file: &std::path::Path,
) -> Result<std::sync::Arc<dyn metriken_query::MetricsSource>, Box<dyn std::error::Error>> {
    open_source_selected(file, &RecordingSelector::default())
}

/// Format recording information for display
pub fn format_recording_info(file_path: &str, data: &dyn MetricsSource) -> String {
    let (start_time, end_time) = data.time_range().unwrap_or((0.0, 0.0));
    let duration_seconds = end_time - start_time;

    let hours = (duration_seconds / 3600.0) as u64;
    let minutes = ((duration_seconds % 3600.0) / 60.0) as u64;
    let seconds = (duration_seconds % 60.0) as u64;

    let duration_str = if hours > 0 {
        format!("{hours}h {minutes}m {seconds}s")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    };

    let start_datetime = DateTime::from_timestamp(start_time as i64, 0)
        .map(|dt: DateTime<Utc>| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| format!("{start_time:.0} (invalid timestamp)"));

    let end_datetime = DateTime::from_timestamp(end_time as i64, 0)
        .map(|dt: DateTime<Utc>| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| format!("{end_time:.0} (invalid timestamp)"));

    // Recordings written before agent versions were captured (and any
    // Prometheus source, which has no agent) carry no `version` metadata. Say
    // so rather than rendering the label with nothing after it, which reads as
    // a rendering bug rather than as an absent fact.
    let version = data.version();
    let version = if version.is_empty() {
        "unknown (recording predates agent-version capture)"
    } else {
        &version
    };

    // Only when the recording has one: a line reading "Accelerator Driver:"
    // with nothing after it is the exact defect this block exists to fix, one
    // field over.
    let accelerator = data
        .metadata_get(crate::parquet_metadata::KEY_SYSTEMINFO)
        .as_deref()
        .and_then(accelerator_driver_line)
        .map(|line| format!("\nAccelerator Driver: {line}"))
        .unwrap_or_default();

    // A recording made before storage was recorded (or on macOS, where there
    // is no sysfs to read it from) has none: the block is left out.
    let storage = data
        .metadata_get(crate::parquet_metadata::KEY_SYSTEMINFO)
        .as_deref()
        .and_then(storage_block)
        .map(|block| format!("\n{block}"))
        .unwrap_or_default();

    format!(
        "Recording Information\n\
         =====================\n\
         File: {}\n\
         Rezolus Version: {}\n\
         Source: {}\n\
         Recording Duration: {} ({:.1} seconds)\n\
         Start Time: {} (epoch: {:.0})\n\
         End Time: {} (epoch: {:.0}){}{}",
        file_path,
        version,
        ::dashboard::identity::display_source(data),
        duration_str,
        duration_seconds,
        start_datetime,
        start_time,
        end_datetime,
        end_time,
        accelerator,
        storage
    )
}

/// The block devices a recording's `systeminfo` lists, one line per device
/// and an indented line per partition: what `nvme list` shows except namespace
/// usage, and the disks, partitions and mounts `lsblk` shows.
///
/// `None` when `systeminfo` has no `storage` (written before it was
/// recorded, on macOS, or by an agent whose storage read took longer than a
/// second) or is unparseable. A field the agent could not
/// read is left out of its line rather than printed blank.
fn storage_block(systeminfo_json: &str) -> Option<String> {
    let info: systeminfo::SystemSummary = serde_json::from_str(systeminfo_json).ok()?;
    if info.storage.is_empty() {
        return None;
    }

    let mounts = |mounts: &[systeminfo::MountSummary], omitted: Option<u64>| -> Option<String> {
        if mounts.is_empty() && omitted.is_none() {
            return None;
        }
        let mut list: Vec<String> = mounts
            .iter()
            .map(|m| match &m.fstype {
                Some(fs) => format!("{} ({fs})", m.mountpoint),
                None => m.mountpoint.clone(),
            })
            .collect();
        if let Some(n) = omitted {
            list.push(format!("and {n} more not recorded"));
        }
        Some(format!("mounted {}", list.join(", ")))
    };

    let mut out = String::from("Storage:");
    for d in &info.storage {
        let lba = match (d.logical_block_size, d.physical_block_size) {
            (Some(l), Some(p)) if l != p => Some(format!("LBA {l} B (physical {p} B)")),
            (Some(l), _) => Some(format!("LBA {l} B")),
            (None, Some(p)) => Some(format!("physical block {p} B")),
            (None, None) => None,
        };
        let fields: Vec<String> = [
            d.vendor.clone(),
            d.model.clone(),
            d.size_bytes.map(decimal_bytes),
            d.nsid.map(|n| format!("nsid {n}")),
            lba,
            d.metadata_bytes.map(|m| format!("metadata {m} B")),
            d.firmware.as_ref().map(|f| format!("firmware {f}")),
            d.serial.as_ref().map(|s| format!("serial {s}")),
            d.controller.as_ref().map(|c| format!("controller {c}")),
            d.transport.clone(),
            d.generic.as_ref().map(|g| format!("generic {g}")),
            d.rotational
                .map(|r| if r { "rotational" } else { "non-rotational" }.to_string()),
            d.scheduler.as_ref().map(|s| format!("scheduler {s}")),
            d.nr_requests.map(|n| format!("nr_requests {n}")),
            d.max_sectors_kb.map(|k| format!("max_sectors_kb {k}")),
            d.dm_name.as_ref().map(|n| format!("dm {n}")),
            (!d.slaves.is_empty()).then(|| format!("on {}", d.slaves.join(" "))),
            mounts(&d.mounts, d.mounts_omitted),
        ]
        .into_iter()
        .flatten()
        .collect();
        out.push_str(&format!("\n  {}", d.name));
        if !fields.is_empty() {
            out.push_str(&format!(": {}", fields.join(", ")));
        }
        for p in &d.partitions {
            let fields: Vec<String> = [
                p.size_bytes.map(decimal_bytes),
                mounts(&p.mounts, p.mounts_omitted),
            ]
            .into_iter()
            .flatten()
            .collect();
            out.push_str(&format!("\n    {}", p.name));
            if !fields.is_empty() {
                out.push_str(&format!(": {}", fields.join(", ")));
            }
        }
    }
    Some(out)
}

/// A capacity in decimal units, as drive vendors and `nvme list` state it.
fn decimal_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "kB", "MB", "GB", "TB", "PB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// The accelerator driver(s) a recording was taken against, read out of its
/// `systeminfo`.
///
/// Surfaced beside the agent version because the two answer the same question
/// — which software produced these numbers — and a driver upgrade moves GPU
/// metrics exactly as a sampler change does (issue #1195). The fact already
/// rides along in `systeminfo.gpus[].driver`; this only puts it where a reader
/// looks. `None` when the recording has no GPU reporting one, or when
/// `systeminfo` is absent or unparseable.
fn accelerator_driver_line(systeminfo_json: &str) -> Option<String> {
    let info: systeminfo::SystemSummary = serde_json::from_str(systeminfo_json).ok()?;

    // Deduplicated by (vendor, driver) and counted: a host with eight
    // identical GPUs should read as one driver, not eight copies of it — and a
    // host whose GPUs disagree about their driver is exactly the interesting
    // case, so the pairs are kept distinct rather than folded to the first.
    let mut seen: Vec<((&str, &str), usize)> = Vec::new();
    for gpu in &info.gpus {
        let driver = match gpu.driver.as_deref() {
            Some(d) if !d.is_empty() => d,
            _ => continue,
        };
        let vendor = if gpu.vendor.is_empty() {
            "gpu"
        } else {
            gpu.vendor.as_str()
        };
        match seen.iter_mut().find(|(key, _)| *key == (vendor, driver)) {
            Some((_, count)) => *count += 1,
            None => seen.push(((vendor, driver), 1)),
        }
    }

    if seen.is_empty() {
        return None;
    }

    Some(
        seen.iter()
            .map(|((vendor, driver), count)| {
                if *count > 1 {
                    format!("{vendor} {driver} ({count} devices)")
                } else {
                    format!("{vendor} {driver}")
                }
            })
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// Run the MCP server or execute MCP commands
pub fn run(config: Config) {
    // Destructured rather than passed whole: `run_server` takes only what it
    // uses, so no path hands the server a selector it will never consult.
    let Config {
        verbose,
        recording,
        mode,
        server,
    } = config;
    match mode {
        Mode::Server => run_server(verbose, server),
        Mode::AnalyzeCorrelation {
            file,
            query1,
            query2,
        } => run_analyze_correlation(file, query1, query2, &recording),
        Mode::DescribeRecording { file } => run_describe_recording(file, &recording),
        Mode::DescribeMetrics { file } => run_describe_metrics(file, &recording),
        Mode::DetectAnomalies { file, query } => run_detect_anomalies(file, query, &recording),
        Mode::Query {
            file,
            query,
            start,
            end,
            step,
            above,
            display,
        } => run_query(file, query, &recording, start, end, step, above, display),
        Mode::ExtractFeatures { file } => run_extract_features(file, &recording),
        Mode::Install(opts) => std::process::exit(install::run(&opts)),
    }
}

fn run_server(verbose: u8, options: server::ServerOptions) {
    let _log_drain = configure_logging(verbosity_to_level(verbose));

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("rezolus")
        .build()
        .expect("failed to launch async runtime");

    ctrlc::set_handler(move || {
        std::process::exit(2);
    })
    .expect("failed to set ctrl-c handler");

    rt.block_on(async {
        let mut server = server::Server::with_options(options);
        if let Err(e) = server.run_stdio().await {
            eprintln!("MCP server error: {e}");
            std::process::exit(1);
        }
    });
}

fn run_analyze_correlation(
    file: PathBuf,
    query1: String,
    query2: String,
    selector: &RecordingSelector,
) {
    // Both queries are evaluated against the SAME recording: a correlation is
    // only meaningful within one, so one selector for the pair is the whole
    // story here — this is not a cross-recording comparison.
    let reader = match open_source_selected(&file, selector) {
        Ok(r) => r,
        Err(e) => {
            // Not "parquet file": the input may well be a .rez archive, and
            // the errors this prints are mostly ABOUT that archive's
            // recordings.
            eprintln!("Failed to load recording: {e}");
            std::process::exit(1);
        }
    };

    match correlation::calculate_correlation(reader.as_ref(), &query1, &query2) {
        Ok(result) => {
            println!("{}", correlation::format_correlation_result(&result));
        }
        Err(e) => {
            eprintln!("Correlation analysis failed: {e}");
            std::process::exit(1);
        }
    }
}

/// The text `describe-recording` prints.
///
/// Split from `run_describe_recording` so the behavior is testable without a
/// process exit: this is the tool an agent reaches for first, and it is the
/// one that used to fail on a multi-recording archive.
pub(crate) fn describe_recording_output(
    file: &std::path::Path,
    selector: &RecordingSelector,
    syntax: SelectorSyntax,
) -> Result<String, Box<dyn std::error::Error>> {
    // ONE open of the recordings, and every branch below is decided from what
    // it returned. (The clock section opens the catalog again to read its
    // offsets; it decides no branch.)
    //
    // This used to open the archive twice — `detect_rez_format` +
    // `open_recordings` to decide whether to list, both discarded, then
    // `open_source_selected` doing the same work again. That cost a measured
    // ~20% on a 13-table archive and scales with table count (neither
    // container's probe is catalog-only), the same 2x the opener itself was
    // written to avoid. Worse, it was a TOCTOU: a `.rez` is readable while a
    // writer appends to it, so a rowless arm sealing its first segment
    // between the two opens flipped the candidate count and turned this
    // summary into a "Pick one" error about an archive the first open had
    // already resolved.
    match open_selected_labeled(file, selector, syntax, true) {
        Ok(opened) if !opened.combined.is_empty() => Ok(listing(
            format!(
                "{} holds {} recordings of one run, read together: every series carries its \
                 recording's labels, so a matcher on one (`{{host=\"...\"}}`) selects its \
                 series. One agent process recorded twice over the same time is one \
                 recording, read once. Separate recordings \
                 whose labels are identical are told apart in queries by `__recording__` \
                 (the archive index of each one's first source), which no recording selector \
                 can name:",
                file.display(),
                opened.combined.len()
            ),
            &opened.combined,
            Some(&opened.combined_positions),
            syntax,
            Some("Run any tool with one of the selectors above to read that recording alone."),
        ) + &format_errata(&opened.errata, true)
            + &sampler_health::format_health(
                &opened.health,
                Some(&opened.combined),
                &opened.combined_positions,
            )
            + &clock::format_clock(file, &opened.clock, true)),
        Ok(opened) => {
            // Every arm is empty: report the ARCHIVE. `format_recording_info`
            // would otherwise print arm 0's metadata as though the file held
            // one recording, saying nothing about the others or about the
            // fact that nothing was captured at all.
            if !opened.all_empty_recordings.is_empty() {
                return Ok(listing(
                    format!(
                        "{} holds {} recordings, none of which produced any rows — nothing was \
                         captured to analyze. It holds:",
                        file.display(),
                        opened.all_empty_recordings.len()
                    ),
                    &opened.all_empty_recordings,
                    None,
                    syntax,
                    // No invitation to analyze one: there is nothing in any
                    // of them to analyze. The selectors are still printed —
                    // naming an arm is how a caller confirms WHICH endpoint
                    // reported nothing — but promising an analysis would be
                    // the same empty promise this listing exists to avoid.
                    None,
                ));
            }
            Ok(
                format_recording_info(file.to_str().unwrap_or("<unknown>"), opened.reader.as_ref())
                    + &format_errata(&opened.errata, false)
                    + &sampler_health::format_health(&opened.health, None, &[])
                    + &clock::format_clock(file, &opened.clock, false),
            )
        }
        // With no selector, a multi-recording archive is LISTED rather than
        // refused. `describe-recording` is documented as the place to start,
        // so making the first tool an agent calls the one that explains what
        // to call next is the whole point — the analysis tools render this
        // same case as the failure it is for them.
        Err(OpenError::NeedsSelection {
            candidates,
            positions,
            ..
        }) => Ok(listing(
            // "recordings WITH DATA", not bare "recordings". `candidates`
            // already excludes arms that produced no rows, and
            // `open_source_with_pool`'s own NoMatch message names a dead arm
            // as "recorded but produced no rows" rather than pretending it
            // isn't there. Saying bare "N recordings" here would give a count
            // an agent can't reconcile with that later message the moment an
            // archive has a dead arm.
            format!(
                "{} holds {} recordings with data (a multi-host or A/B archive):",
                file.display(),
                candidates.len()
            ),
            &candidates,
            Some(&positions),
            syntax,
            Some("Run any tool with one of the selectors above to analyze that recording."),
        )),
        Err(e) => Err(e.into()),
    }
}

/// A lead line, the recordings under it, and the closing line that fits.
///
/// The closing line is conditional because `describe_candidates` renders no
/// selector for a recording no selector can name (identical or subsumed label
/// sets). An archive where that is true of EVERY recording printed a listing
/// with zero selectors in it followed by "Run any tool with one of the
/// selectors above" — pointing at nothing, and exiting 0 while doing it.
fn listing(
    lead: String,
    recordings: &[std::collections::BTreeMap<String, String>],
    positions: Option<&[usize]>,
    syntax: SelectorSyntax,
    invite: Option<&str>,
) -> String {
    let close = if recording_selector::any_selectable(recordings) {
        invite
    } else {
        Some("No recording in this archive can be selected by labels.")
    };
    // Every recording carries its archive position here: the refusal of a
    // two-file comparison sends the user to this listing for the positions
    // `recording combine --ab` takes.
    let identity: Vec<usize> = (0..recordings.len()).collect();
    let body = describe_candidates_at(
        recordings,
        positions.unwrap_or(&identity),
        &[],
        syntax,
        env!("CARGO_BIN_NAME"),
        true,
    );
    match close {
        Some(close) => format!("{lead}\n{body}\n{close}"),
        // `body` ends in a newline (one entry per line), so trim rather than
        // close with a dangling blank line.
        None => format!("{lead}\n{}", body.trim_end()),
    }
}

fn run_describe_recording(file: PathBuf, selector: &RecordingSelector) {
    match describe_recording_output(&file, selector, SelectorSyntax::Flag("--recording")) {
        Ok(out) => println!("{out}"),
        Err(e) => {
            eprintln!("Failed to load recording: {e}");
            std::process::exit(1);
        }
    }
}

fn run_describe_metrics(file: PathBuf, selector: &RecordingSelector) {
    let opened =
        match open_selected_labeled(&file, selector, SelectorSyntax::Flag("--recording"), true) {
            Ok(o) => o,
            Err(e) => {
                eprintln!("Failed to load recording: {e}");
                std::process::exit(1);
            }
        };

    let output = describe_metrics::format_metrics_description(
        opened.reader.as_ref(),
        &opened.errata,
        &opened.health,
        !opened.combined.is_empty(),
    );
    println!("{output}");
}

fn run_detect_anomalies(file: PathBuf, query: Option<String>, selector: &RecordingSelector) {
    let reader = match open_source_selected(&file, selector) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Failed to load recording: {e}");
            std::process::exit(1);
        }
    };

    if let Some(query) = query {
        match anomaly_detection::detect_anomalies(reader.as_ref(), &query) {
            Ok(result) => {
                println!(
                    "{}",
                    anomaly_detection::format_anomaly_detection_result(&result)
                );
            }
            Err(e) => {
                eprintln!("Anomaly detection failed: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    run_exhaustive_detection(reader);
}

struct MetricAnomalySummary {
    metric: String,
    metric_type: String,
    total: usize,
    high: usize,
    medium: usize,
    low: usize,
    max_severity: f64,
}

impl MetricAnomalySummary {
    fn new(metric: String, metric_type: String, anomalies: &[anomaly_detection::Anomaly]) -> Self {
        use anomaly_detection::AnomalySeverity;
        let count =
            |f: fn(&AnomalySeverity) -> bool| anomalies.iter().filter(|a| f(&a.severity)).count();
        Self {
            metric,
            metric_type,
            total: anomalies.len(),
            high: count(|s| matches!(s, AnomalySeverity::High | AnomalySeverity::Critical)),
            medium: count(|s| matches!(s, AnomalySeverity::Medium)),
            low: count(|s| matches!(s, AnomalySeverity::Low)),
            // Not `anomalies[0]`: this does not depend on their order.
            max_severity: anomalies
                .iter()
                .map(|a| a.severity_score)
                .fold(0.0, f64::max),
        }
    }
}

/// Anomalies of an exhaustive sweep, counted by kind.
#[derive(Debug, Default, PartialEq)]
struct KindCounts {
    point_outlier: usize,
    combined: usize,
    level_shift: usize,
    trend_change: usize,
}

impl KindCounts {
    fn add(&mut self, anomalies: &[anomaly_detection::Anomaly]) {
        use anomaly_detection::AnomalyType;
        for anomaly in anomalies {
            *match anomaly.anomaly_type {
                AnomalyType::PointOutlier => &mut self.point_outlier,
                AnomalyType::Combined => &mut self.combined,
                AnomalyType::LevelShift => &mut self.level_shift,
                AnomalyType::TrendChange => &mut self.trend_change,
            } += 1;
        }
    }
}

impl std::fmt::Display for KindCounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "PointOutlier {}, Combined {}, LevelShift {}, TrendChange {}",
            self.point_outlier, self.combined, self.level_shift, self.trend_change
        )
    }
}

fn sort_metric_anomalies(metrics: &mut [MetricAnomalySummary]) {
    // Rank metrics by their most severe anomaly, matching the detailed output.
    metrics.sort_by(|a, b| {
        b.max_severity
            .total_cmp(&a.max_severity)
            .then_with(|| a.metric.cmp(&b.metric))
    });
}

fn run_exhaustive_detection(reader: Arc<dyn MetricsSource>) {
    // Metrics to skip - these are raw building blocks or redundant metrics
    let skip_metrics = [
        // CPU building blocks - only meaningful when combined
        "cpu_tsc",          // Raw TSC counter - only useful for frequency calculation
        "cpu_aperf",        // Actual perf counter - combine with mperf for frequency
        "cpu_mperf",        // Max perf counter - combine with aperf for frequency
        "cgroup_cpu_aperf", // Same for cgroup versions
        "cgroup_cpu_mperf",
        // NUMA metrics - analyze local, other (remote) and miss instead of these
        "memory_numa_hit",        // local + other - miss
        "memory_numa_foreign",    // Equals memory_numa_miss in /proc/vmstat's system-wide sum
        "memory_numa_interleave", // Rarely used policy
        // Cgroup CPU bandwidth config - skip static configuration values
        "cgroup_cpu_bandwidth_periods", // Total periods elapsed - not actionable
        "cgroup_cpu_bandwidth_period_duration", // Static config value
        "cgroup_cpu_bandwidth_quota",   // Static config value
        "cgroup_cpuset_cpus",           // Static config value
    ];

    let mut metrics_to_analyze = Vec::new();

    for name in reader.counter_names() {
        if !skip_metrics.contains(&name.as_str()) {
            metrics_to_analyze.push((name.to_string(), "counter", None));
        }
    }

    for name in reader.gauge_names() {
        if !skip_metrics.contains(&name.as_str()) {
            metrics_to_analyze.push((name.to_string(), "gauge", None));
        }
    }

    for name in reader.histogram_names() {
        metrics_to_analyze.push((name.to_string(), "histogram_p50", None));
        metrics_to_analyze.push((name.to_string(), "histogram_p90", None));
        metrics_to_analyze.push((name.to_string(), "histogram_p99", None));
    }

    // Add derived metrics that combine raw counters into meaningful calculations
    let mut derived_metrics = Vec::new();

    // CPU Frequency = (aperf / mperf) - shows actual vs max performance
    if reader.has_counter("cpu_aperf") && reader.has_counter("cpu_mperf") {
        derived_metrics.push((
            "cpu_frequency_ratio".to_string(),
            "derived",
            Some("sum(irate(cpu_aperf[1m])) / sum(irate(cpu_mperf[1m]))".to_string()),
        ));
    }

    // CPU Instructions Per Cycle (IPC) - efficiency metric
    if reader.has_counter("cpu_instructions") && reader.has_counter("cpu_cycles") {
        derived_metrics.push((
            "cpu_instructions_per_cycle".to_string(),
            "derived",
            Some("sum(irate(cpu_instructions[1m])) / sum(irate(cpu_cycles[1m]))".to_string()),
        ));
    }

    // Cgroup versions of the same
    if reader.has_counter("cgroup_cpu_aperf") && reader.has_counter("cgroup_cpu_mperf") {
        derived_metrics.push((
            "cgroup_cpu_frequency_ratio".to_string(),
            "derived",
            Some("sum(irate(cgroup_cpu_aperf[1m])) / sum(irate(cgroup_cpu_mperf[1m]))".to_string()),
        ));
    }

    if reader.has_counter("cgroup_cpu_instructions") && reader.has_counter("cgroup_cpu_cycles") {
        derived_metrics.push((
            "cgroup_cpu_instructions_per_cycle".to_string(),
            "derived",
            Some(
                "sum(irate(cgroup_cpu_instructions[1m])) / sum(irate(cgroup_cpu_cycles[1m]))"
                    .to_string(),
            ),
        ));
    }

    metrics_to_analyze.extend(derived_metrics);

    println!(
        "Exhaustive Anomaly Detection\n\
         ============================\n\
         Analyzing {} metrics from recording\n",
        metrics_to_analyze.len()
    );

    let mut total_anomalies = 0;
    let mut by_kind = KindCounts::default();
    let mut metrics_with_anomalies = Vec::new();
    let mut judged_in_bounds = 0;

    for (metric_name, metric_type, custom_query) in &metrics_to_analyze {
        let query = if let Some(q) = custom_query {
            q.clone()
        } else {
            match &**metric_type {
                "counter" => format!("sum(irate({}[1m]))", metric_name),
                "gauge" => format!("sum({})", metric_name),
                "histogram_p50" => format!("histogram_quantile(0.50, {})", metric_name),
                "histogram_p90" => format!("histogram_quantile(0.90, {})", metric_name),
                "histogram_p99" => format!("histogram_quantile(0.99, {})", metric_name),
                _ => continue,
            }
        };

        match anomaly_detection::detect_anomalies(reader.as_ref(), &query) {
            Ok(result) => {
                if result.le_bounds_reached.is_some() {
                    judged_in_bounds += 1;
                }
                if !result.anomalies.is_empty() {
                    total_anomalies += result.anomalies.len();
                    by_kind.add(&result.anomalies);
                    metrics_with_anomalies.push(MetricAnomalySummary::new(
                        metric_name.clone(),
                        metric_type.to_string(),
                        &result.anomalies,
                    ));
                }
            }
            Err(_e) => {
                // Silently skip metrics that fail (e.g., histograms that don't exist)
            }
        }
    }

    println!("\nSummary");
    println!("=======");
    println!(
        "Analyzed {} metrics, found anomalies in {} metrics",
        metrics_to_analyze.len(),
        metrics_with_anomalies.len()
    );
    println!("Total anomalies detected: {}", total_anomalies);
    println!("By kind: {}", by_kind);
    if judged_in_bounds > 0 {
        println!(
            "{judged_in_bounds} quantiles of histograms scraped from Prometheus: {}",
            anomaly_detection::le_bounds_rule()
        );
    }
    println!();

    if !metrics_with_anomalies.is_empty() {
        println!("Metrics with Anomalies:");
        println!("----------------------");

        sort_metric_anomalies(&mut metrics_with_anomalies);

        for MetricAnomalySummary {
            metric,
            metric_type,
            total,
            high,
            medium,
            low,
            max_severity,
        } in metrics_with_anomalies
        {
            let type_label = match metric_type.as_ref() {
                "counter" => "COUNTER",
                "gauge" => "GAUGE",
                "histogram_p50" => "HISTOGRAM (p50)",
                "histogram_p90" => "HISTOGRAM (p90)",
                "histogram_p99" => "HISTOGRAM (p99)",
                "derived" => "DERIVED",
                _ => &metric_type,
            };

            println!(
                "• {} ({}) - {} anomalies, max score {:.1} (HIGH: {}, MEDIUM: {}, LOW: {})",
                metric, type_label, total, max_severity, high, medium, low
            );
        }

        println!(
            "\nRun 'detect-anomalies <file> <metric>' for detailed analysis of specific metrics."
        );
    }
}

// Window arguments remain explicit, as in dashboard::display_wire::display_query.
#[allow(clippy::too_many_arguments)]
fn run_query(
    file: PathBuf,
    query: String,
    selector: &RecordingSelector,
    start: Option<f64>,
    end: Option<f64>,
    step: Option<f64>,
    above: Option<f64>,
    display: metriken_query::DisplayOptions,
) {
    let reader = match open_source_selected(&file, selector) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Failed to load recording: {e}");
            std::process::exit(1);
        }
    };

    let window = match window::resolve(reader.time_range(), start, end, step) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("Query failed: {e}");
            std::process::exit(1);
        }
    };

    match window::query(reader.as_ref(), &query, &window) {
        Ok(result) => {
            println!(
                "Window: {} to {} (Unix seconds), step {} s\n",
                window.start, window.end, window.step
            );
            println!("{}", format_query_result(&result, above));
            // Keep the CLI's full-resolution statistics (and --above) intact.
            // Long series additionally expose the same bounded JSON as MCP.
            if above.is_none() && dashboard::display_json::needs_decimation(&result, display.budget)
            {
                println!(
                    "{}",
                    dashboard::display_json::encode_query_json(
                        reader.as_ref(),
                        &result,
                        window.read_start,
                        window.covered_end,
                        window.step,
                        &display,
                    )
                    .expect("query results serialize as JSON")
                );
            }
        }
        Err(e) => {
            eprintln!("Query failed: {e}");
            std::process::exit(1);
        }
    }
}

fn run_extract_features(file: PathBuf, selector: &RecordingSelector) {
    // The labeled open, for its `rezolus_native`: a recording's `source` can
    // be the endpoint name the caller chose, so deciding sampler inference
    // from that field alone would leave every unlabeled metric `unattributed`
    // on an agent recording with a user-chosen name.
    let opened =
        match open_selected_labeled(&file, selector, SelectorSyntax::Flag("--recording"), false) {
            Ok(o) => o,
            Err(e) => {
                eprintln!("Failed to load recording: {e}");
                std::process::exit(1);
            }
        };
    let provenance = opened.provenance();
    let reader = opened.reader;

    match crate::analysis::extract::extract(reader.as_ref(), provenance) {
        Ok(record) => match serde_json::to_string_pretty(&record) {
            Ok(json) => println!("{json}"),
            Err(e) => {
                eprintln!("Failed to serialize record: {e}");
                std::process::exit(1);
            }
        },
        Err(e) => {
            eprintln!("Feature extraction failed: {e}");
            std::process::exit(1);
        }
    }
}

fn format_query_result(result: &QueryResult, above: Option<f64>) -> String {
    use std::fmt::Write;
    let mut output = String::new();

    match result {
        QueryResult::Vector { result, .. } => {
            writeln!(&mut output, "Instant Vector Result:").unwrap();
            writeln!(&mut output, "======================").unwrap();
            if result.is_empty() {
                writeln!(&mut output, "No series matched.").unwrap();
            }
            for sample in result {
                let bound = sample
                    .interval
                    .map(|(lo, hi)| format!("  [{}, {}]", fixed6(lo), fixed6(hi)))
                    .unwrap_or_default();
                writeln!(
                    &mut output,
                    "{} = {}{}",
                    format_metric(&sample.metric),
                    num(sample.value.1),
                    bound
                )
                .unwrap();
            }
        }
        QueryResult::Matrix { result, .. } => {
            writeln!(&mut output, "Range Vector Result:").unwrap();
            writeln!(&mut output, "====================").unwrap();
            if result.is_empty() {
                writeln!(&mut output, "No series matched.").unwrap();
            }
            for series in result {
                writeln!(&mut output, "{}:", format_metric(&series.metric)).unwrap();
                writeln!(
                    &mut output,
                    "  Time series with {} points",
                    series.values.len()
                )
                .unwrap();
                if !series.values.is_empty() {
                    let first = &series.values[0];
                    let last = &series.values[series.values.len() - 1];
                    // Acquisition-window uncertainty bounds, where the result carries them.
                    let ivl = series.intervals.as_ref();
                    let bound = |i: usize| -> String {
                        ivl.and_then(|v| v.get(i))
                            .map(|(lo, hi)| format!("  [{}, {}]", fixed6(*lo), fixed6(*hi)))
                            .unwrap_or_default()
                    };
                    writeln!(
                        &mut output,
                        "  First: {} = {}{}",
                        first.0,
                        num(first.1),
                        bound(0)
                    )
                    .unwrap();
                    writeln!(
                        &mut output,
                        "  Last:  {} = {}{}",
                        last.0,
                        num(last.1),
                        bound(series.values.len() - 1)
                    )
                    .unwrap();
                    if ivl.is_some() {
                        writeln!(&mut output, "  (bounds = acquisition-window uncertainty)")
                            .unwrap();
                    }

                    let values: Vec<f64> = series.values.iter().map(|(_, v)| *v).collect();
                    let stats = window::stats(&values, above);
                    if let Some(t) = above {
                        writeln!(
                            &mut output,
                            "  Active: {} of {} points above {}",
                            stats.active,
                            stats.points,
                            num(t)
                        )
                        .unwrap();
                    }
                    if let Some(v) = &stats.values {
                        writeln!(&mut output, "  Min:   {}", num(v.min)).unwrap();
                        writeln!(&mut output, "  Max:   {}", num(v.max)).unwrap();
                        writeln!(&mut output, "  Mean:  {}", num(v.mean)).unwrap();
                        writeln!(&mut output, "  p50:   {}", num(v.p50)).unwrap();
                        writeln!(&mut output, "  p90:   {}", num(v.p90)).unwrap();
                        writeln!(&mut output, "  p99:   {}", num(v.p99)).unwrap();
                    }
                    // A +Inf quantile is one past the histogram's highest
                    // finite bucket (metriken-query 0.47); say how many.
                    let inf = values.iter().filter(|v| **v == f64::INFINITY).count();
                    if inf > 0 {
                        writeln!(
                            &mut output,
                            "  +Inf:  {inf} of {} points (above the histogram's highest finite bucket)",
                            values.len()
                        )
                        .unwrap();
                    }
                }
                writeln!(&mut output).unwrap();
            }
        }
        QueryResult::Scalar { result, .. } => {
            writeln!(&mut output, "Scalar Result:").unwrap();
            writeln!(&mut output, "==============").unwrap();
            writeln!(&mut output, "{} = {}", result.0, num(result.1)).unwrap();
        }
        QueryResult::HistogramHeatmap { result, .. } => {
            writeln!(&mut output, "Histogram Heatmap Result:").unwrap();
            writeln!(&mut output, "=========================").unwrap();
            writeln!(
                &mut output,
                "Time points: {}, Buckets: {}, Data points: {}",
                result.timestamps.len(),
                result.bucket_bounds.len(),
                result.data.len()
            )
            .unwrap();
            writeln!(
                &mut output,
                "Value range: {:.2} - {:.2}",
                result.min_value, result.max_value
            )
            .unwrap();
        }
    }
    // What the query's result says about itself (a conflict between two
    // sources of one process, say), one JSON object a line as the MCP
    // `query` tool returns them.
    if !result.notices().is_empty() {
        writeln!(&mut output, "Notices:").unwrap();
        for notice in result.notices() {
            let line = serde_json::to_string(notice).unwrap_or_default();
            writeln!(&mut output, "  {line}").unwrap();
        }
    }

    output
}

/// A value as the query JSON writes it: `+Inf`, `-Inf` and `NaN` as
/// Prometheus spells them (Rust's `Display` gives `inf`), finite values as
/// `Display` gives them.
fn num(v: f64) -> String {
    match v {
        f64::INFINITY => "+Inf".to_string(),
        f64::NEG_INFINITY => "-Inf".to_string(),
        v if v.is_nan() => "NaN".to_string(),
        v => v.to_string(),
    }
}

/// `num`, with a finite value to six decimal places.
fn fixed6(v: f64) -> String {
    if v.is_finite() {
        format!("{v:.6}")
    } else {
        num(v)
    }
}

fn format_metric(metric: &std::collections::HashMap<String, String>) -> String {
    if metric.is_empty() {
        return String::from("{}");
    }

    let mut parts: Vec<String> = metric
        .iter()
        .map(|(k, v)| format!("{}=\"{}\"", k, v))
        .collect();
    parts.sort();

    format!("{{{}}}", parts.join(", "))
}

/// MCP operation mode
pub enum Mode {
    Server,
    AnalyzeCorrelation {
        file: PathBuf,
        query1: String,
        query2: String,
    },
    DescribeRecording {
        file: PathBuf,
    },
    DescribeMetrics {
        file: PathBuf,
    },
    DetectAnomalies {
        file: PathBuf,
        query: Option<String>,
    },
    Query {
        file: PathBuf,
        query: String,
        start: Option<f64>,
        end: Option<f64>,
        step: Option<f64>,
        above: Option<f64>,
        display: metriken_query::DisplayOptions,
    },
    /// Extract structured features from a recording as JSON
    ExtractFeatures {
        file: PathBuf,
    },
    /// Register the stdio server with a client and install the skill.
    Install(install::InstallOptions),
}

/// MCP server configuration
pub struct Config {
    pub verbose: u8,
    /// Which recording of a multi-recording `.rez` to read.
    ///
    /// On `Config` rather than on each `Mode` variant because it applies to
    /// every subcommand alike — the same reason `verbose` lives here.
    ///
    /// Always empty for `Mode::Server`: the stdio server takes a selector per
    /// tool call, so `--recording` is declared on the six analysis
    /// subcommands only and clap refuses it on the bare `rezolus mcp`. That
    /// refusal is the point — a process-wide selector the server never
    /// consulted would be accepted and silently do nothing.
    pub recording: RecordingSelector,
    pub mode: Mode,
    /// What the stdio server enables; read only by `Mode::Server`.
    pub server: server::ServerOptions,
}

impl TryFrom<ArgMatches> for Config {
    type Error = String;

    fn try_from(args: ArgMatches) -> Result<Self, String> {
        let verbose = args.get_count("VERBOSE");

        // Read from the SUBCOMMAND's matches: `--recording` is declared per
        // subcommand, so the top-level matches never carry it. `None` is
        // server mode, which has no selector to read (see `Config.recording`).
        // `install` declares none either, and `try_get_many` answers absent.
        let recording = match args.subcommand() {
            // `try_get_many`, not `get_many`: the latter PANICS on an arg id
            // the matched subcommand never declared, and this lookup runs for
            // whichever subcommand matched. The first analysis subcommand
            // added without `recording_arg()` would abort inside clap rather
            // than run; absent means "no selector", like every other
            // subcommand that omits the flag.
            Some((_, sub)) => RecordingSelector::parse(
                "--recording",
                sub.try_get_many::<String>("RECORDING")
                    .ok()
                    .flatten()
                    .into_iter()
                    .flatten()
                    .cloned(),
            )?,
            None => RecordingSelector::default(),
        };

        let mode = match args.subcommand() {
            Some(("analyze-correlation", sub_args)) => {
                let file = sub_args
                    .get_one::<PathBuf>("FILE")
                    .ok_or("File argument is required")?
                    .clone();
                let query1 = sub_args
                    .get_one::<String>("QUERY1")
                    .ok_or("Query1 argument is required")?
                    .clone();
                let query2 = sub_args
                    .get_one::<String>("QUERY2")
                    .ok_or("Query2 argument is required")?
                    .clone();

                Mode::AnalyzeCorrelation {
                    file,
                    query1,
                    query2,
                }
            }
            Some(("describe-recording", sub_args)) => {
                let file = sub_args
                    .get_one::<PathBuf>("FILE")
                    .ok_or("File argument is required")?
                    .clone();
                Mode::DescribeRecording { file }
            }
            Some(("describe-metrics", sub_args)) => {
                let file = sub_args
                    .get_one::<PathBuf>("FILE")
                    .ok_or("File argument is required")?
                    .clone();
                Mode::DescribeMetrics { file }
            }
            Some(("detect-anomalies", sub_args)) => {
                let file = sub_args
                    .get_one::<PathBuf>("FILE")
                    .ok_or("File argument is required")?
                    .clone();
                let query = sub_args.get_one::<String>("QUERY").cloned();
                Mode::DetectAnomalies { file, query }
            }
            Some(("query", sub_args)) => {
                let file = sub_args
                    .get_one::<PathBuf>("FILE")
                    .ok_or("File argument is required")?
                    .clone();
                let query = sub_args
                    .get_one::<String>("QUERY")
                    .ok_or("Query argument is required")?
                    .clone();
                let instant = |key: &str| {
                    sub_args
                        .get_one::<String>(key)
                        .map(|s| window::instant_of_str(s, &format!("--{key}")))
                        .transpose()
                };
                let start = instant("start")?;
                let end = instant("end")?;
                let step = sub_args
                    .get_one::<String>("step")
                    .map(|s| window::step_of_str(s))
                    .transpose()?;
                let above = sub_args.get_one::<f64>("above").copied();
                let display = metriken_query::DisplayOptions {
                    budget: *sub_args.get_one::<usize>("points").unwrap(),
                    band: *sub_args.get_one::<[f64; 2]>("band").unwrap(),
                    ..Default::default()
                };
                Mode::Query {
                    file,
                    query,
                    start,
                    end,
                    step,
                    above,
                    display,
                }
            }
            Some(("extract-features", sub_args)) => {
                let file = sub_args
                    .get_one::<PathBuf>("FILE")
                    .ok_or("File argument is required")?
                    .clone();
                Mode::ExtractFeatures { file }
            }
            Some(("install", sub_args)) => {
                let server = server::ServerOptions {
                    allow_mutating: sub_args.get_flag("INSTALL_ALLOW_MUTATING"),
                    viewer_url: sub_args
                        .get_one::<String>("INSTALL_VIEWER_URL")
                        .map(|u| link::validate_base(u))
                        .transpose()?,
                };
                Mode::Install(install::InstallOptions {
                    scope: install::Scope::parse(
                        sub_args
                            .get_one::<String>("SCOPE")
                            .map(String::as_str)
                            .unwrap_or("user"),
                    )?,
                    server,
                    skill: !sub_args.get_flag("NO_SKILL"),
                    dry_run: sub_args.get_flag("DRY_RUN"),
                    binary: None,
                    project_dir: None,
                    home: None,
                    cli: None,
                })
            }
            _ => Mode::Server,
        };

        let mut server = server::ServerOptions {
            allow_mutating: args.get_flag("ALLOW_MUTATING"),
            viewer_url: args.get_one::<String>("VIEWER_URL").cloned(),
        };
        if !matches!(mode, Mode::Server) {
            let set = [
                (server.allow_mutating, "--allow-mutating"),
                (server.viewer_url.is_some(), "--viewer-url"),
            ];
            if let Some((_, flag)) = set.iter().find(|(on, _)| *on) {
                return Err(format!(
                    "{flag} applies to the stdio server only; the one-shot subcommands read"
                ));
            }
        }
        if let Some(url) = &server.viewer_url {
            server.viewer_url = Some(link::validate_base(url)?);
        }

        Ok(Config {
            verbose,
            recording,
            mode,
            server,
        })
    }
}

/// The `--recording` selector, declared identically on every analysis
/// subcommand.
///
/// One definition rather than six copies: this is the flag an agent reads
/// out of `--help` and types back, so the six must not drift into six
/// slightly different explanations of the same thing.
///
/// Deliberately NOT declared on the top-level `mcp` command. The stdio
/// server resolves a selector per tool call, so a process-wide one would
/// apply to nothing; leaving it off makes `rezolus mcp --recording ...` a
/// clap error instead of an accepted flag that silently does nothing.
fn recording_arg() -> clap::Arg {
    clap::Arg::new("RECORDING")
        .long("recording")
        .value_name("KEY=VALUE")
        // Hard-wrapped, and with a self-contained first line: clap is built
        // here without `wrap_help`, so it prints this verbatim (one endless
        // line otherwise) and `-h` leads with that first line.
        .help(
            "Which recording of a multi-recording archive to read, as key=value (e.g. --recording alias=redis)\n\
             Repeatable: the pairs are ANDed and must together name exactly one\n\
             recording. Matching none or several is an error, never a guess.\n\
             Without it, the recordings of one run are read together, each series\n\
             under its recording's labels; extract-features, and any tool on a\n\
             comparison (recordings carrying `arm`), need it.\n\
             Run `rezolus mcp describe-recording FILE` with no --recording to list\n\
             an archive's recordings and the selector that picks each one.",
        )
        .action(clap::ArgAction::Append)
}

/// Create the MCP subcommand
pub fn command() -> Command {
    Command::new("mcp")
        .about("Run Rezolus MCP server for AI analysis or execute analysis commands")
        .long_about(
            "AI-assisted analysis of a recording, a .dendro archive. With no subcommand,\n\
             runs as a Model Context Protocol server over stdio for an LLM client. Each\n\
             subcommand also runs one-shot from the CLI, printing the same analysis to\n\
             stdout. A .rez archive or .parquet file from an earlier release is refused\n\
             with the command that converts it: `rezolus recording upgrade FILE`.\n\n\
             SUBCOMMANDS:\n    \
             describe-recording   Summarize a recording (source, version, time range, duration)\n    \
             describe-metrics     List every metric in a recording with its type and labels\n    \
             query                Run a PromQL query against a recording\n    \
             detect-anomalies     Flag anomalies for one metric, or exhaustively across all\n    \
             analyze-correlation  Correlate two PromQL series over the recording\n    \
             extract-features     Extract structured features from a recording as JSON\n    \
             install              Register the server with Claude Code and install its skill\n\n\
             A good workflow is describe-metrics (see what's there) → query / detect-anomalies\n\
             (dig in). Run `rezolus mcp <subcommand> --help` for per-subcommand examples.\n\n\
             The stdio server also has tools with no CLI form: add_event marks an instant\n\
             or range in the recording, run_checks evaluates its KPI checks (and writes the\n\
             verdicts with annotate=true), viewer_link builds a link that opens a running\n\
             viewer at a section and time range (a full URL with --viewer-url), and, only\n\
             with --allow-mutating, remove_events takes events out again.\n\n\
             EXAMPLES:\n    \
             # Run as a stdio MCP server for an LLM client\n    \
             rezolus mcp\n\n    \
             # One-shot: list the metrics in a recording\n    \
             rezolus mcp describe-metrics file.dendro\n\n    \
             # One-shot: run a PromQL query\n    \
             rezolus mcp query file.dendro \"sum(irate(cpu_cycles[1m]))\"\n\n    \
             # Register with Claude Code (user scope) and install the skill\n    \
             rezolus mcp install",
        )
        .arg(
            clap::Arg::new("VERBOSE")
                .long("verbose")
                .short('v')
                .help("Increase verbosity")
                .action(clap::ArgAction::Count),
        )
        .arg(
            clap::Arg::new("ALLOW_MUTATING")
                .long("allow-mutating")
                .help(
                    "Enable the mutating tools in the stdio server (remove_events)\n\
                     The read tools and the additive ones (add_event, run_checks) are always on:\n\
                     the worst a wrong additive call does is add an event. A mutating tool can\n\
                     take another person's events out of a shared recording, so it is off\n\
                     unless the operator starting the server says otherwise. Server mode only.",
                )
                .action(clap::ArgAction::SetTrue),
        )
        .arg(
            clap::Arg::new("VIEWER_URL")
                .long("viewer-url")
                .value_name("URL")
                .help(
                    "Address of a running `rezolus view`, e.g. http://127.0.0.1:4200 (server mode only)\n\
                     The viewer_link tool then returns a full URL; without it the tool returns the\n\
                     query string and hash fragment for the client to append to a viewer's address.",
                ),
        )
        .subcommand(
            Command::new("analyze-correlation")
                .about("Analyze correlation between two metrics using the full recording")
                .long_about(
                    "Compute how two PromQL series move together across the whole recording\n\
                     (Pearson correlation plus supporting stats). Useful for testing a hunch\n\
                     that one metric drives another — e.g. does CPU usage track memory growth.\n\n\
                     Both arguments are full PromQL expressions, not bare metric names; wrap\n\
                     counters in rate()/irate() as you would in a query.\n\n\
                     Values are paired by time (each point at its nearest step of the query\n\
                     grid), so two series covering different spans (two recordings of a\n\
                     combined archive, a series with gaps) are compared only where both\n\
                     have points. The output gives the pair count and the fraction of each\n\
                     series' points it covers, and warns when that is under half of both. A\n\
                     positive lag means the second series follows the first.\n\n\
                     EXAMPLE:\n    \
                     rezolus mcp analyze-correlation file.dendro \\\n        \
                     \"irate(cgroup_cpu_usage[1m])\" \"cgroup_memory_used\"",
                )
                .arg(
                    clap::Arg::new("FILE")
                        .help("Recording to analyze: a .dendro archive")
                        .value_parser(clap::value_parser!(PathBuf))
                        .required(true)
                        .index(1),
                )
                .arg(
                    clap::Arg::new("QUERY1")
                        .help("First PromQL query (e.g., 'irate(cgroup_cpu_usage[1m])')")
                        .required(true)
                        .index(2),
                )
                .arg(
                    clap::Arg::new("QUERY2")
                        .help("Second PromQL query (e.g., 'cgroup_memory_used')")
                        .required(true)
                        .index(3),
                )
                .arg(recording_arg()),
        )
        .subcommand(
            Command::new("describe-recording")
                .about("Describe the contents of a recording file")
                .long_about(
                    "Print a high-level summary of a recording: source, Rezolus version, the\n\
                     wall-clock time range it spans, and total duration. Start here to confirm\n\
                     you have the right file before querying it.\n\n\
                     EXAMPLE:\n    \
                     rezolus mcp describe-recording file.dendro",
                )
                .arg(
                    clap::Arg::new("FILE")
                        .help("Recording to describe: a .dendro archive")
                        .value_parser(clap::value_parser!(PathBuf))
                        .required(true)
                        .index(1),
                )
                .arg(recording_arg()),
        )
        .subcommand(
            Command::new("describe-metrics")
                .about("List and describe all metrics available in a recording")
                .long_about(
                    "List every metric in a recording with its type (counter/gauge/histogram),\n\
                     help text, and labels. Run this before `query` or `analyze-correlation` to\n\
                     find exact metric names and see how to phrase a PromQL expression for each\n\
                     type.\n\n\
                     EXAMPLE:\n    \
                     rezolus mcp describe-metrics file.dendro",
                )
                .arg(
                    clap::Arg::new("FILE")
                        .help("Recording to analyze: a .dendro archive")
                        .value_parser(clap::value_parser!(PathBuf))
                        .required(true)
                        .index(1),
                )
                .arg(recording_arg()),
        )
        .subcommand(
            Command::new("detect-anomalies")
                .about("Detect anomalies in time series data using MAD, CUSUM, and FFT analysis")
                .long_about(
                    "Detect anomalies in time series data using MAD, CUSUM, and FFT analysis.\n\n\
                     If QUERY is provided, analyzes that specific metric.\n\
                     If QUERY is omitted, performs exhaustive analysis on all metrics in the recording.\n\n\
                     EXAMPLES:\n    \
                     # Sweep every metric in the recording\n    \
                     rezolus mcp detect-anomalies out.dendro\n\n    \
                     # Focus on one metric\n    \
                     rezolus mcp detect-anomalies out.dendro cpu_usage"
                )
                .arg(
                    clap::Arg::new("FILE")
                        .help("Recording to analyze: a .dendro archive")
                        .value_parser(clap::value_parser!(PathBuf))
                        .required(true)
                        .index(1),
                )
                .arg(
                    clap::Arg::new("QUERY")
                        .help(
                            "Optional PromQL query or metric name (e.g., 'cpu_usage' or 'sum(irate(cpu_cycles[1m]))')\n\
                             If omitted, analyzes all metrics in the recording",
                        )
                        .required(false)
                        .index(2),
                )
                .arg(recording_arg()),
        )
        .subcommand(
            Command::new("query")
                .about("Execute a PromQL query against a recording and display results")
                .long_about(
                    "Execute a PromQL query against a recording and display results.\n\n\
                     For example queries and patterns, run 'describe-metrics' first to see\n\
                     available metrics and common query examples.\n\n\
                     rate()/irate() values print an acquisition-window uncertainty band\n\
                     [lo, hi] next to the value (derived from per-observation acquisition\n\
                     windows). A scalar op scales the band (e.g. rate(x)*k), and a\n\
                     series-op-series combines both operands' bands by interval arithmetic —\n\
                     widening first to the union span when the two came from different\n\
                     acquisition tables. Queries with no rate() and no histogram have no band\n\
                     to show.\n\n\
                     The query is evaluated at the multiples of --step (counted from the\n\
                     Unix epoch) from --start to --end: by default every second of the\n\
                     recording (a coarser whole-second step on a recording of more than a\n\
                     million seconds). A query combining samplers of different cadence is\n\
                     evaluated at the slower one's rows instead, and histogram_quantile()\n\
                     and the other histogram functions without a stride argument give one\n\
                     point per row that holds observations, wherever the step falls (a\n\
                     gauge histogram gives one per step; histogram_quantiles([q], h, STEP)\n\
                     gives one per step). irate() is the rate over one step, so a\n\
                     larger step also averages over a longer interval; a rate() at --start\n\
                     reads data from before it. No point after the recording's last row is\n\
                     printed.\n\n\
                     Each series prints its point count, its first and last points, and\n\
                     lines Min:, Max:, Mean:, p50:, p90: and p99: over all its points that\n\
                     are not NaN (percentiles by nearest rank). With --above VALUE those\n\
                     statistics are over the points strictly above VALUE, and a line\n\
                     \"Active: K of N points above VALUE\" comes first. A series with no\n\
                     such point (none above VALUE, or every point NaN) prints no statistics\n\
                     lines.\n\n\
                     When any series has more points than --points (default 200), the\n\
                     statistics are followed by one line of JSON holding the whole result,\n\
                     as the MCP query tool returns it: each series over --points as at most\n\
                     that many buckets {t, min, lo, median, hi, max}, with decimated: true,\n\
                     bucket_width in seconds and raw_points, and each other series with all\n\
                     its values. Each bucket is bucket_width long and starts at a multiple\n\
                     of bucket_width from the Unix epoch. t is that start (a bucket of one\n\
                     point has that point's time). A point less than 1e-4 bucket widths\n\
                     before a boundary is counted in the bucket after it. Non-finite points\n\
                     are left out of the buckets and counted in nonfinite_points. When no\n\
                     series has more points than --points, only the statistics are printed.\n\
                     --band LO,HI sets the quantiles lo and hi (default 0.25,0.75, the IQR).\n\
                     The statistics use every point; with --above no JSON is printed.\n\n\
                     EXAMPLES:\n    \
                     # Total cycles per second across all CPUs\n    \
                     rezolus mcp query out.dendro 'sum(irate(cpu_cycles[1m]))'\n\n    \
                     # A ratio: both operands' bands are combined\n    \
                     rezolus mcp query out.dendro 'sum(irate(cpu_usage[1m])) / cpu_cores'\n\n    \
                     # Block IO throughput over the seconds above 500 MB/s, in a window\n    \
                     rezolus mcp query out.dendro 'sum(irate(blockio_bytes[1m]))' \\\n        \
                     --start 2026-11-13T15:00:00Z --end 2026-11-13T15:30:00Z --above 5e8"
                )
                .arg(
                    clap::Arg::new("FILE")
                        .help("Recording to query: a .dendro archive")
                        .value_parser(clap::value_parser!(PathBuf))
                        .required(true)
                        .index(1),
                )
                .arg(
                    clap::Arg::new("QUERY")
                        .help("PromQL query (e.g., 'sum(irate(cpu_cycles[1m]))')")
                        .required(true)
                        .index(2),
                )
                .arg(
                    clap::Arg::new("start")
                        .long("start")
                        .value_name("TIME")
                        .help(
                            "Start of the window: Unix seconds or RFC 3339 (default: the recording's start)",
                        ),
                )
                .arg(
                    clap::Arg::new("end")
                        .long("end")
                        .value_name("TIME")
                        .help(
                            "End of the window, included: Unix seconds or RFC 3339 (default: the recording's end)",
                        ),
                )
                .arg(
                    clap::Arg::new("step")
                        .long("step")
                        .value_name("DURATION")
                        .help("Time between evaluations: seconds or humantime such as 10s (default: 1s, coarser past a million seconds)"),
                )
                .arg(
                    clap::Arg::new("points")
                        .long("points")
                        .value_name("N")
                        .default_value("200")
                        .hide_default_value(true)
                        .value_parser(|s: &str| {
                            s.parse::<usize>()
                                .ok()
                                .filter(|n| *n > 0)
                                .ok_or("--points must be a positive integer")
                        })
                        .help("Most points a series may have before it is bucketed (default: 200); when a series has more, the result is also printed as JSON with that series in at most N buckets"),
                )
                .arg(
                    clap::Arg::new("band")
                        .long("band")
                        .value_name("LO,HI")
                        .default_value("0.25,0.75")
                        .hide_default_value(true)
                        .value_parser(window::band_of_str)
                        .help("Quantiles lo and hi of each bucket, 0 <= LO <= HI <= 1 (default: 0.25,0.75, the IQR)"),
                )
                .arg(
                    clap::Arg::new("above")
                        .long("above")
                        .value_name("VALUE")
                        .value_parser(|s: &str| {
                            s.parse::<f64>()
                                .ok()
                                .filter(|v| v.is_finite())
                                .ok_or_else(|| format!("{s:?} is not a finite number"))
                        })
                        .allow_negative_numbers(true)
                        .help("Compute each series' statistics over its points strictly above VALUE"),
                )
                .arg(recording_arg()),
        )
        .subcommand(
            Command::new("extract-features")
                .about("Extract structured features from a recording as JSON")
                .long_about(
                    "Produce a deterministic, versioned overview record of a recording's \
                     Rezolus-native features (per-metric stats, noise class, anomalies, \
                     regime shifts, acquisition-window uncertainty, correlations, resource \
                     rankings, subsystem coverage) as JSON on stdout. The record is the \
                     input half of a recording assessment. Requires a recording of at \
                     least 10 seconds.\n\n\
                     EXAMPLES:\n    \
                     # Emit the feature record\n    \
                     rezolus mcp extract-features out.dendro\n\n    \
                     # Keep it for an assessment step\n    \
                     rezolus mcp extract-features out.dendro > features.json",
                )
                .arg(
                    clap::Arg::new("FILE")
                        .help("Recording to analyze: a .dendro archive")
                        .value_parser(clap::value_parser!(PathBuf))
                        .required(true)
                        .index(1),
                )
                .arg(recording_arg()),
        )
        .subcommand(
            Command::new("install")
                .about("Register the stdio server with Claude Code and install its skill")
                .long_about(
                    "Register this binary as the `rezolus` MCP server with Claude Code and install\n\
                     the `rezolus-mcp` skill, which tells the client how to investigate a recording\n\
                     (discovery before query, the recording selector, what to write back).\n\n\
                     Registration runs `claude mcp add` when `claude` is on PATH, in the scope given\n\
                     (user by default: every project; project: this directory's .mcp.json). An\n\
                     existing rezolus entry is replaced, so re-running after an upgrade or with new\n\
                     server flags is the way to change it. Without `claude` on PATH, project scope\n\
                     writes .mcp.json directly (merged into any existing one) and user scope prints\n\
                     the command to run.\n\n\
                     The skill goes to ~/.claude/skills/rezolus-mcp/SKILL.md (user; under\n\
                     $CLAUDE_CONFIG_DIR/skills/ when that is set) or .claude/skills/rezolus-mcp/SKILL.md\n\
                     (project). A file already there is replaced only when it is this skill; anything\n\
                     else, including a symlink, is refused.\n\n\
                     Claude Code resolves a server name local > project > user. When another scope's\n\
                     rezolus entry would win over the one written, install says so and names the\n\
                     command that removes it.\n\n\
                     The server flags given here (--allow-mutating, --viewer-url) are\n\
                     baked into the registered command, so the server the client starts has them.\n\n\
                     EXAMPLES:\n    \
                     rezolus mcp install\n    \
                     rezolus mcp install --scope project\n    \
                     rezolus mcp install --dry-run",
                )
                .arg(
                    clap::Arg::new("SCOPE")
                        .long("scope")
                        .value_name("SCOPE")
                        .value_parser(["user", "project"])
                        .default_value("user")
                        .help("Where to register and where the skill goes: user (every project) or project (this directory)"),
                )
                .arg(
                    clap::Arg::new("INSTALL_ALLOW_MUTATING")
                        .long("allow-mutating")
                        .help("Register the server with --allow-mutating (enables remove_events)")
                        .action(clap::ArgAction::SetTrue),
                )
                .arg(
                    clap::Arg::new("INSTALL_VIEWER_URL")
                        .long("viewer-url")
                        .value_name("URL")
                        .help("Register the server with --viewer-url URL (viewer_link returns full URLs)"),
                )
                .arg(
                    clap::Arg::new("NO_SKILL")
                        .long("no-skill")
                        .help("Register the server only; do not install the skill")
                        .action(clap::ArgAction::SetTrue),
                )
                .arg(
                    clap::Arg::new("DRY_RUN")
                        .long("dry-run")
                        .help("Report what would be done and change nothing")
                        .action(clap::ArgAction::SetTrue),
                ),
        )
}

#[cfg(test)]
mod clock_test;
#[cfg(test)]
mod errata_test;

#[cfg(test)]
mod sampler_health_test;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use metriken::Window;
    use metriken_exposition::{Counter, Snapshot};
    use std::collections::{BTreeMap, HashMap};

    #[test]
    fn exhaustive_anomalies_sort_by_severity_before_counts() {
        let mut metrics: Vec<_> = [
            ("many_small", 200, 1.0),
            ("z_step", 1, 5.0),
            ("a_step", 2, 5.0),
        ]
        .into_iter()
        .map(|(name, total, max_severity)| MetricAnomalySummary {
            metric: name.to_string(),
            metric_type: "gauge".to_string(),
            total,
            high: total,
            medium: 0,
            low: 0,
            max_severity,
        })
        .collect();
        sort_metric_anomalies(&mut metrics);
        assert!(metrics
            .windows(2)
            .all(|m| m[0].max_severity >= m[1].max_severity));
        assert_eq!(
            metrics
                .iter()
                .map(|m| m.metric.as_str())
                .collect::<Vec<_>>(),
            ["a_step", "z_step", "many_small"]
        );
    }

    #[test]
    fn kind_counts_count_each_kind() {
        use anomaly_detection::{Anomaly, AnomalySeverity, AnomalyType};
        let anomalies: Vec<Anomaly> = [
            AnomalyType::PointOutlier,
            AnomalyType::Combined,
            AnomalyType::PointOutlier,
            AnomalyType::TrendChange,
        ]
        .into_iter()
        .enumerate()
        .map(|(index, anomaly_type)| Anomaly {
            timestamp: index as f64,
            value: 0.0,
            index,
            anomaly_type,
            severity: AnomalySeverity::Low,
            severity_score: 1.0,
            confidence: 0.9,
        })
        .collect();
        let mut counts = KindCounts::default();
        counts.add(&anomalies);
        counts.add(&anomalies[..1]);
        assert_eq!(
            counts.to_string(),
            "PointOutlier 3, Combined 1, LevelShift 0, TrendChange 1"
        );
    }

    #[test]
    fn metric_summary_takes_the_max_score_in_any_order() {
        use anomaly_detection::{Anomaly, AnomalySeverity, AnomalyType};
        let anomalies: Vec<Anomaly> = [
            (1.0, AnomalySeverity::Low),
            (12.0, AnomalySeverity::Critical),
            (4.0, AnomalySeverity::Medium),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (severity_score, severity))| Anomaly {
            timestamp: index as f64,
            value: 0.0,
            index,
            anomaly_type: AnomalyType::PointOutlier,
            severity,
            severity_score,
            confidence: 0.9,
        })
        .collect();
        let summary = MetricAnomalySummary::new("m".into(), "gauge".into(), &anomalies);
        assert_eq!(summary.max_severity, 12.0);
        assert_eq!(
            (summary.total, summary.high, summary.medium, summary.low),
            (3, 1, 1, 1)
        );
    }

    #[test]
    fn format_query_result_shows_rate_bounds() {
        use metriken_query::{MatrixSample, QueryResult};
        let mut metric = HashMap::new();
        metric.insert("__name__".to_string(), "rate".to_string());
        let with = QueryResult::Matrix {
            result: vec![
                MatrixSample::new(metric.clone(), vec![(1.0, 300.0), (2.0, 310.0)])
                    .with_intervals(Some(vec![(291.26, 306.12), (300.0, 320.0)])),
            ],
            notices: Vec::new(),
        };
        let s = format_query_result(&with, None);
        assert!(s.contains("[291.26"), "expected bound in output: {s}");
        assert!(s.contains("acquisition-window uncertainty"), "{s}");

        // No intervals → no bound text.
        let without = QueryResult::Matrix {
            result: vec![MatrixSample::new(metric, vec![(1.0, 300.0)])],
            notices: Vec::new(),
        };
        let s2 = format_query_result(&without, None);
        assert!(!s2.contains('['), "no bounds expected: {s2}");
    }

    /// A +Inf quantile prints as `+Inf`, as the query JSON writes it, not
    /// as Rust's `inf`, with its open band and a count of such points.
    #[test]
    fn format_query_result_prints_infinity_as_prometheus_does() {
        use metriken_query::{MatrixSample, QueryResult};
        let result = QueryResult::Matrix {
            result: vec![MatrixSample::new(
                HashMap::new(),
                vec![(1.0, 2.5e9), (2.0, f64::INFINITY)],
            )
            .with_intervals(Some(vec![(2.0e9, 2.5e9), (1.0e10, f64::INFINITY)]))],
            notices: Vec::new(),
        };
        let s = format_query_result(&result, None);
        assert!(
            s.contains("Last:  2 = +Inf  [10000000000.000000, +Inf]"),
            "{s}"
        );
        assert!(s.contains("Max:   +Inf"), "{s}");
        assert!(s.contains("+Inf:  1 of 2 points"), "{s}");
        assert!(!s.contains(" inf") && !s.contains("[inf"), "{s}");

        let scalar = QueryResult::Scalar {
            result: (1.0, f64::NAN),
            notices: Vec::new(),
        };
        assert!(format_query_result(&scalar, None).contains("1 = NaN"));
    }

    /// A result's notices follow the table, one JSON object a line; a
    /// result without any prints no notices heading.
    #[test]
    fn format_query_result_shows_notices() {
        use metriken_query::{MatrixSample, Notice, QueryResult};
        let notice = Notice::conflict(
            [("__name__".to_string(), "c".to_string())].into(),
            vec!["u0".to_string(), "u1".to_string()],
            1.0,
            2,
        );
        let with = QueryResult::Matrix {
            result: vec![MatrixSample::new(HashMap::new(), vec![(1.0, 300.0)])],
            notices: vec![notice.clone()],
        };
        let s = format_query_result(&with, None);
        let line = serde_json::to_string(&notice).unwrap();
        assert!(s.contains(&format!("Notices:\n  {line}\n")), "{s}");
        let without = QueryResult::Matrix {
            result: vec![MatrixSample::new(HashMap::new(), vec![(1.0, 300.0)])],
            notices: Vec::new(),
        };
        assert!(!format_query_result(&without, None).contains("Notices"));
    }

    fn counter(name: &str, sampler: &str, v: u64, w: Option<Window>) -> Counter {
        ::rez::fixtures::counter(name, sampler, v, w)
    }

    fn snap(ts: u64, counters: Vec<Counter>) -> Snapshot {
        ::rez::fixtures::snap_counters(ts, counters)
    }

    /// Three rows of a `cpu_usage` counter `cpu_cycles`, 1 s apart from 1 s.
    fn three_rows() -> Vec<(Snapshot, u64)> {
        (0..3u64)
            .map(|t| {
                let ts = 1_000_000_000 * (t + 1);
                let w = Some(Window::new(ts - 50_000_000, ts));
                (snap(ts, vec![counter("cpu_cycles", "cpu_usage", t, w)]), ts)
            })
            .collect()
    }

    /// A finalized dendro archive at `path` of one recording per label set,
    /// its `source` (if any) mirrored into its metadata, holding
    /// [`three_rows`] when `with_rows` says so (default yes).
    fn write_recordings(
        path: &std::path::Path,
        recordings: &[BTreeMap<String, String>],
        with_rows: &[bool],
    ) {
        let sources: Vec<::rez::fixtures::Source> = recordings
            .iter()
            .enumerate()
            .map(|(i, labels)| ::rez::fixtures::Source {
                labels: labels.clone(),
                // A `source` metadata key equal to the label, as a recorder
                // before metriken-recorder 0.6 wrote it. Tests identify which
                // arm came back by reading it, so a helper that left it
                // empty would make that check vacuous.
                metadata: labels
                    .get("source")
                    .map(|s| [("source".to_string(), s.clone())].into_iter().collect())
                    .unwrap_or_default(),
                rows: if with_rows.get(i).copied().unwrap_or(true) {
                    three_rows()
                } else {
                    Vec::new()
                },
            })
            .collect();
        ::rez::fixtures::write_dendro(path, &sources, None, ::rez::fixtures::Finish::Finalized);
    }

    /// A dendro archive opens; a `.rez` and a parquet file are refused,
    /// naming the upgrade.
    #[test]
    fn open_source_reads_archives_and_refuses_legacy_files() {
        let dir = tempfile::tempdir().unwrap();
        let dendro_path = dir.path().join("rec.dendro");
        multi_recording(&dendro_path, &["rezolus"], &[true]);
        let source = open_source(&dendro_path).unwrap();
        assert!(!source.counter_names().is_empty());

        let rez_path = ::rez::fixtures::committed_rez("v2.rez", dir.path());
        let parquet_path = dir.path().join("rec.parquet");
        bare_parquet(&parquet_path);
        for path in [&rez_path, &parquet_path] {
            let err = open_source(path).err().unwrap().to_string();
            assert!(
                err.contains("rezolus recording upgrade"),
                "{}: {err}",
                path.display()
            );
        }
    }

    /// A bare parquet table at `path`: the one sealed segment of a dendro
    /// archive of [`three_rows`], labelled `source=rezolus`.
    fn bare_parquet(path: &std::path::Path) {
        use metriken_storage::Catalog;
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("rec.dendro");
        multi_recording(&archive, &["rezolus"], &[true]);
        let catalog = metriken_storage::DendroCatalog::open(&archive).unwrap();
        let source = catalog.sources().unwrap()[0].id;
        let table = catalog.tables(source).unwrap().remove(0);
        let (seq, _) = catalog.segment_meta(source, &table).unwrap()[0];
        let bytes = catalog.segment_bytes(source, &table, seq).unwrap().unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// Build an archive holding one recording per `source`, each with rows.
    pub(crate) fn multi_recording(path: &std::path::Path, sources: &[&str], with_rows: &[bool]) {
        multi_recording_with_arms(path, sources, &vec![None; sources.len()], with_rows)
    }

    /// As `multi_recording`, plus an optional `arm` label per recording.
    ///
    /// `source` is unique per recording and `host` is shared by all of them,
    /// so with those two alone every selector either names one recording or
    /// names them all. An `arm` shared by SOME of the recordings is what makes
    /// a partial match possible, which is the only way to tell a listing that
    /// renders the recordings a selector matched from one that renders every
    /// recording it could have matched.
    pub(crate) fn multi_recording_with_arms(
        path: &std::path::Path,
        sources: &[&str],
        arms: &[Option<&str>],
        with_rows: &[bool],
    ) {
        let labels: Vec<BTreeMap<String, String>> = sources
            .iter()
            .enumerate()
            .map(|(i, source)| {
                // `host` is shared across the arms on purpose: with `source`
                // as the only label, no selector could ever match two
                // recordings, and the ambiguous path — the one that must not
                // silently fall through to the first arm — would be
                // untestable through this helper. A real multi-endpoint
                // capture of one host's two services looks exactly like this.
                let mut labels: BTreeMap<String, String> = [
                    ("source".to_string(), source.to_string()),
                    ("host".to_string(), "web-01".to_string()),
                ]
                .into_iter()
                .collect();
                if let Some(arm) = arms.get(i).copied().flatten() {
                    labels.insert("arm".to_string(), arm.to_string());
                }
                labels
            })
            .collect();
        write_recordings(path, &labels, with_rows);
    }

    /// Build a multi-recording archive from arbitrary label maps.
    ///
    /// The general form behind the `source`/`arm` helpers, for tests that need
    /// label sets those cannot express — e.g. two recordings whose canonical
    /// `\u{1}`-joined renders COLLIDE while the maps differ, which is what the
    /// cache-identity aliasing test needs. Each recording gets three rows of a
    /// counter and its `source` (if any) mirrored into its metadata.
    pub(crate) fn multi_recording_with_labels(
        path: &std::path::Path,
        recordings: &[BTreeMap<String, String>],
    ) {
        write_recordings(path, recordings, &[]);
    }

    /// A multi-recording archive with no selector is refused here, with a
    /// message, rather than opened into one view of every recording.
    ///
    /// `record --endpoint a --endpoint b -o out.dendro` produces this shape.
    /// Flattened, every query is answered from both recordings, so
    /// `extract-features` and `detect-anomalies` would report one record
    /// mixing both arms.
    ///
    /// Companion to `no_selector_on_a_multi_recording_archive_lists_them`,
    /// which pins the listing itself; this one pins the count and the
    /// suggestions the message must not make.
    #[test]
    fn open_source_refuses_a_multi_recording_archive_with_a_message() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        // `arm` makes it a comparison; one run is read combined.
        multi_recording_with_arms(
            &path,
            &["redis", "valkey"],
            &[Some("ab"), Some("ab")],
            &[true, true],
        );

        let msg = match open_source(&path) {
            Ok(_) => panic!("a 2-recording archive must be refused"),
            Err(e) => e.to_string(),
        };
        assert!(
            msg.contains("2 recordings with data"),
            "the message must say how many recordings carry DATA — the count is of \
             candidates, not of what the archive holds, and the two differ whenever \
             an arm produced no rows: {msg}"
        );
        // No longer asserts that the message points at `rezolus view`, and
        // deliberately so: the fix on offer is now `--recording`, which reads
        // the arm the caller asked about in the tool they are already in.
        // Sending them to another tool would be worse advice than the listing.
        assert!(
            !msg.contains("recording filter"),
            "must not suggest `filter`, which cannot split by recording: {msg}"
        );
        assert!(
            !msg.contains("Re-record"),
            "must not tell the caller to re-record what they can now select: {msg}"
        );
    }

    /// An arm that produced no rows must NOT trigger the refusal.
    ///
    /// It collides with nothing, so the flattened view answers correctly from
    /// the arm that has data. Refusing here would reject exactly the run this
    /// branch's endpoint-activation fix is about — one endpoint up, one that
    /// never produced a sample.
    #[test]
    fn open_source_accepts_an_archive_whose_second_arm_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one-empty.dendro");
        multi_recording(&path, &["redis", "valkey"], &[true, false]);

        let source = open_source(&path).expect("an empty second arm must not refuse");
        assert_eq!(
            source.counter_names(),
            vec!["cpu_cycles".to_string()],
            "and the arm that has data must be the one that is read"
        );
    }

    /// A v3 `.rez` is refused like the other legacy containers.
    #[test]
    fn open_source_refuses_a_v3_rez() {
        let dir = tempfile::tempdir().unwrap();
        let rez_path = ::rez::fixtures::committed_rez("v3.rez", dir.path());
        let err = open_source(&rez_path).err().unwrap().to_string();
        assert!(err.contains("v3 .rez archive"), "{err}");
    }

    #[test]
    fn a_selector_picks_the_named_recording() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        multi_recording(&path, &["redis", "valkey"], &[true, true]);

        let sel = RecordingSelector::parse("--recording", ["source=valkey".to_string()]).unwrap();
        let src = open_source_selected(&path, &sel).expect("the selector names one recording");
        // Asserted by VALUE, not merely "some series came back": both arms
        // hold `cpu_cycles`, so an assertion that data exists would pass even
        // if the wrong arm were opened.
        assert_eq!(src.counter_names(), vec!["cpu_cycles".to_string()]);
        assert_eq!(
            src.metadata_get("source").as_deref(),
            Some("valkey"),
            "the reader must be the valkey arm, not the first one"
        );
    }

    /// With no selector, a multi-recording archive is still refused — but now
    /// the message lists the recordings and the flag that picks each one,
    /// rather than telling the caller to re-record.
    #[test]
    fn no_selector_on_a_multi_recording_archive_lists_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        // `arm` makes it a comparison; one run is read combined.
        multi_recording_with_arms(
            &path,
            &["redis", "valkey"],
            &[Some("ab"), Some("ab")],
            &[true, true],
        );

        let msg = match open_source(&path) {
            Ok(_) => panic!("must not silently pick an arm"),
            Err(e) => e.to_string(),
        };
        assert!(msg.contains("source=redis"), "{msg}");
        assert!(msg.contains("source=valkey"), "{msg}");
        assert!(msg.contains("--recording"), "{msg}");
    }

    /// An archive of several recordings of one run is read combined when no
    /// selector names one, as the viewer opens it: each series carries its
    /// recording's labels. `--recording` still narrows, `describe-recording`
    /// lists the recordings, and `extract-features`, whose record describes
    /// one recording, still asks for one.
    #[test]
    fn a_one_run_archive_is_read_combined() {
        let dir = tempfile::tempdir().unwrap();
        let path = crate::viewer::combined_test::two_hosts(dir.path());

        let reader = open_source(&path).expect("one run opens combined");
        let hosts: std::collections::BTreeSet<String> = reader
            .counter_labels("cpu_usage")
            .into_iter()
            .filter_map(|l| l.get("host").cloned())
            .collect();
        assert_eq!(hosts, ["h1", "h2"].map(String::from).into());
        // What the CHANGELOG points a single-host query at.
        let (start, end) = reader.time_range().unwrap();
        let per_host = |q: &str| match reader.query_range(q, start, end, 1.0).unwrap() {
            metriken_query::QueryResult::Matrix { result, .. } => result.len(),
            other => panic!("{q}: {other:?}"),
        };
        assert_eq!(
            per_host("sum by (host) (irate(cpu_usage[5m])) / on (host) cpu_cores"),
            2
        );

        let sel = RecordingSelector::parse("--recording", ["host=h2".to_string()]).unwrap();
        let one = open_source_selected(&path, &sel).unwrap();
        assert_eq!(one.counter_labels("cpu_usage").len(), 2, "h2's two CPUs");

        let out = describe_recording_output(
            &path,
            &RecordingSelector::default(),
            SelectorSyntax::Flag("--recording"),
        )
        .unwrap();
        assert!(
            out.contains("2 recordings of one run, read together"),
            "{out}"
        );
        assert!(out.contains("--recording host=h1"), "{out}");

        match open_selected_labeled(
            &path,
            &RecordingSelector::default(),
            SelectorSyntax::Flag("--recording"),
            false,
        ) {
            Err(OpenError::NeedsSelection { candidates, .. }) => assert_eq!(candidates.len(), 2),
            Err(e) => panic!("{e}"),
            Ok(_) => panic!("extract-features reads one recording"),
        }
    }

    #[test]
    fn a_selector_matching_nothing_lists_the_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        multi_recording(&path, &["redis", "valkey"], &[true, true]);

        let sel = RecordingSelector::parse("--recording", ["source=nope".to_string()]).unwrap();
        let msg = match open_source_selected(&path, &sel) {
            Ok(_) => panic!("must not fall back to any recording"),
            Err(e) => e.to_string(),
        };
        assert!(
            msg.contains("source=nope"),
            "the error names the selector: {msg}"
        );
        assert!(msg.contains("source=redis"), "and lists candidates: {msg}");
    }

    #[test]
    fn an_ambiguous_selector_lists_the_ones_it_matched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        multi_recording(&path, &["redis", "valkey"], &[true, true]);

        // Both arms carry host=web-01, so selecting on it matches two. This
        // must NOT fall through to the first.
        let sel = RecordingSelector::parse("--recording", ["host=web-01".to_string()]).unwrap();
        let msg = match open_source_selected(&path, &sel) {
            Ok(_) => panic!("an ambiguous selector must not pick an arm"),
            Err(e) => e.to_string(),
        };
        assert!(msg.contains("matches 2 recordings"), "{msg}");
        assert!(msg.contains("source=redis"), "{msg}");
        assert!(msg.contains("source=valkey"), "{msg}");
    }

    /// A selector against a parquet file is refused as the file is: it is
    /// not a dendro archive.
    #[test]
    fn a_selector_against_a_parquet_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let parquet_path = dir.path().join("rec.parquet");
        bare_parquet(&parquet_path);

        let sel = RecordingSelector::parse("--recording", ["source=redis".to_string()]).unwrap();
        let msg = match open_source_selected(&parquet_path, &sel) {
            Ok(_) => panic!("a parquet file is not opened"),
            Err(e) => e.to_string(),
        };
        assert!(msg.contains("recording upgrade"), "{msg}");
    }

    #[test]
    fn a_single_recording_archive_is_unaffected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one.dendro");
        multi_recording(&path, &["rezolus"], &[true]);
        assert!(open_source(&path).is_ok(), "no selector needed");
    }

    /// An empty arm must not shadow the arm that has data, even when the two
    /// carry IDENTICAL labels.
    ///
    /// The recorder only warns about duplicate label sets, so this shape is
    /// reachable. Selecting among *candidates* (recordings with tables) and
    /// then locating the chosen one by matching its labels against the FULL
    /// recording list would find the empty duplicate first and hand back a
    /// reader with nothing in it — an analysis run reporting "no data" over
    /// an archive that holds data. Carrying the recording index through the
    /// selection instead is what prevents it.
    /// Every arm empty and a selector given: the caller gets the arm it
    /// named, not the first one.
    ///
    /// The reader carries its recording's own metadata into
    /// `describe-recording` and `extract-features`, so first-matching here
    /// would not merely return "an empty recording" — it would attribute the
    /// empty result to the WRONG endpoint, which is the same wrong-arm
    /// failure the selector exists to prevent, just with no rows to hide it.
    #[test]
    fn an_all_empty_archive_still_honors_the_selector() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("both-empty.dendro");
        multi_recording(&path, &["redis", "valkey"], &[false, false]);

        let sel = RecordingSelector::parse("--recording", ["source=valkey".to_string()]).unwrap();
        let src = open_source_selected(&path, &sel).expect("the named arm still opens");
        assert!(src.counter_names().is_empty(), "it really is empty");
        assert_eq!(
            src.metadata_get("source").as_deref(),
            Some("valkey"),
            "and it must be the arm that was named, not the first one"
        );
    }

    /// ...but with NO selector, an all-empty archive still opens rather than
    /// erroring: reporting one empty recording beats an error about choosing
    /// between recordings that all hold nothing.
    #[test]
    fn an_all_empty_archive_opens_without_a_selector() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("both-empty.dendro");
        multi_recording(&path, &["redis", "valkey"], &[false, false]);

        let src = open_source(&path).expect("an all-empty archive must still open");
        assert!(src.counter_names().is_empty());
    }

    #[test]
    fn a_selector_matching_nothing_in_an_all_empty_archive_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("both-empty.dendro");
        multi_recording(&path, &["redis", "valkey"], &[false, false]);

        let sel = RecordingSelector::parse("--recording", ["source=nope".to_string()]).unwrap();
        let msg = match open_source_selected(&path, &sel) {
            Ok(_) => panic!("must not fall back to an arm the selector did not name"),
            Err(e) => e.to_string(),
        };
        assert!(
            msg.contains("source=redis"),
            "it lists what is there: {msg}"
        );
        assert!(
            !msg.contains("with data"),
            "and must not claim these recordings hold data: {msg}"
        );
    }

    /// Naming a recording that exists but produced no rows must say so, not
    /// "no recording matches".
    ///
    /// The distinction is the whole finding: "that endpoint was never
    /// captured" and "that endpoint was captured and reported nothing" lead
    /// an agent to opposite conclusions, and only the second is true here.
    #[test]
    fn naming_an_empty_recording_says_it_produced_no_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one-empty.dendro");
        multi_recording(&path, &["redis", "valkey"], &[true, false]);

        let sel = RecordingSelector::parse("--recording", ["source=valkey".to_string()]).unwrap();
        let msg = match open_source_selected(&path, &sel) {
            Ok(_) => panic!("an empty arm holds nothing to analyze"),
            Err(e) => e.to_string(),
        };
        assert!(
            msg.contains("produced no rows"),
            "must not report a recorded-but-silent endpoint as absent: {msg}"
        );
        assert!(
            msg.contains("source=valkey"),
            "and must name the recording it found: {msg}"
        );
        assert!(
            msg.contains("source=redis"),
            "then list what can be analyzed: {msg}"
        );
    }

    /// A selector echoed back in an error must be pasteable.
    ///
    /// `Display` joins pairs with a comma, but `parse` splits each argument
    /// on its first `=`, so `--recording host=web-01,source=nope` comes back
    /// as the single label `host="web-01,source=nope"` and fails as a
    /// no-match for an invisible reason. An agent told to adjust and retry
    /// does exactly this paste.
    #[test]
    fn an_echoed_selector_is_in_the_repeatable_flag_form() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        multi_recording(&path, &["redis", "valkey"], &[true, true]);

        let sel = RecordingSelector::parse(
            "--recording",
            ["host=web-01".to_string(), "source=nope".to_string()],
        )
        .unwrap();
        let msg = match open_source_selected(&path, &sel) {
            Ok(_) => panic!("no arm matches source=nope"),
            Err(e) => e.to_string(),
        };
        assert!(
            msg.contains("--recording host=web-01 --recording source=nope"),
            "the echo must be the form that round-trips through parse: {msg}"
        );
        assert!(
            !msg.contains("host=web-01,source=nope"),
            "the comma-joined Display form is not pasteable: {msg}"
        );
    }

    /// An ambiguity listing renders the recordings the selector MATCHED, not
    /// every candidate.
    ///
    /// Needs three arms where a selector matches exactly two: with only two
    /// recordings, every ambiguous selector matches both and a listing that
    /// ignored `hits` would look identical.
    #[test]
    fn an_ambiguity_listing_renders_only_the_matched_recordings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("three.dendro");
        multi_recording_with_arms(
            &path,
            &["redis", "valkey", "memcached"],
            &[Some("a"), Some("a"), Some("b")],
            &[true, true, true],
        );

        let sel = RecordingSelector::parse("--recording", ["arm=a".to_string()]).unwrap();
        let msg = match open_source_selected(&path, &sel) {
            Ok(_) => panic!("arm=a matches two recordings"),
            Err(e) => e.to_string(),
        };
        assert!(msg.contains("matches 2 recordings"), "{msg}");
        assert!(
            msg.contains("source=redis") && msg.contains("source=valkey"),
            "{msg}"
        );
        assert!(
            !msg.contains("memcached"),
            "arm=b was never matched, so listing it would send the caller to a \
             recording their selector excluded: {msg}"
        );
    }

    #[test]
    fn an_empty_arm_with_the_same_labels_does_not_shadow_the_one_with_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dup.dendro");
        multi_recording(&path, &["redis", "redis"], &[false, true]);

        let src = open_source(&path).expect("only one arm has data, so no selector is needed");
        assert_eq!(
            src.counter_names(),
            vec!["cpu_cycles".to_string()],
            "the arm with rows must be the one opened"
        );
    }

    #[test]
    fn describe_recording_lists_the_arms_instead_of_erroring() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        multi_recording(&path, &["redis", "valkey"], &[true, true]);

        let out = describe_recording_output(
            &path,
            &RecordingSelector::default(),
            SelectorSyntax::Flag("--recording"),
        )
        .expect("listing is not an error — it is the answer");
        assert!(out.contains("2 recordings"), "{out}");
        assert!(out.contains("source=redis"), "{out}");
        assert!(out.contains("source=valkey"), "{out}");
        assert!(
            out.contains("--recording"),
            "the listing must hand back the selector to use next: {out}"
        );
    }

    /// The CLI's own listing stays in flag syntax — the front-end split has
    /// to cut both ways, or "render for the caller" degrades into "render
    /// JSON everywhere" and the CLI user is handed a tool-call object.
    /// Companion to `server_listings_render_the_json_selector_not_the_cli_flag`.
    #[test]
    fn cli_listings_render_the_flag_selector_not_the_json_object() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        multi_recording(&path, &["redis", "valkey"], &[true, true]);

        let out = describe_recording_output(
            &path,
            &RecordingSelector::default(),
            SelectorSyntax::Flag("--recording"),
        )
        .expect("listing is the answer");
        assert!(
            out.contains("select with: --recording source=redis"),
            "{out}"
        );
        assert!(
            !out.contains(r#"recording {"#),
            "a shell caller cannot type a JSON tool argument: {out}"
        );

        // And the error leads, not just the listing.
        let sel = RecordingSelector::parse("--recording", ["source=nope".to_string()]).unwrap();
        let msg = match open_source_selected(&path, &sel) {
            Ok(_) => panic!("source=nope names no arm"),
            Err(e) => e.to_string(),
        };
        assert!(msg.contains("--recording source=nope"), "{msg}");
        assert!(!msg.contains(r#"recording {"#), "{msg}");
    }

    #[test]
    fn describe_recording_with_a_selector_describes_that_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        multi_recording(&path, &["redis", "valkey"], &[true, true]);

        let sel = RecordingSelector::parse("--recording", ["source=redis".to_string()]).unwrap();
        let out =
            describe_recording_output(&path, &sel, SelectorSyntax::Flag("--recording")).unwrap();
        assert!(
            out.contains("Recording Information"),
            "a selected recording gets the ordinary single-recording format: {out}"
        );
    }

    /// A dead arm must not be folded into the count the listing advertises.
    ///
    /// Three recordings, one of them empty: the listing must say "2
    /// recordings" (with data), never "3 recordings" — the archive's own
    /// `describe_candidates` universe only ever includes recordings that hold
    /// rows, so claiming 3 would promise a selector listing that isn't there.
    /// And it must not claim just "2 recordings" as if that were the whole
    /// archive either, since a caller who later names the dead arm gets
    /// `open_source_with_pool`'s "recorded but produced no rows" message for
    /// it — the two messages have to be reconcilable, not contradictory.
    #[test]
    fn describe_recording_does_not_count_a_dead_arm_as_a_recording() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("triple.dendro");
        multi_recording_with_arms(
            &path,
            &["redis", "valkey", "memcached"],
            &[Some("ab"), Some("ab"), Some("ab")],
            &[true, true, false],
        );

        let out = describe_recording_output(
            &path,
            &RecordingSelector::default(),
            SelectorSyntax::Flag("--recording"),
        )
        .expect("two live arms still means \"pick one\", not an error");
        assert!(
            out.contains("2 recordings with data"),
            "must count only the arms that hold rows, and say so: {out}"
        );
        assert!(
            !out.contains("3 recordings"),
            "must not report the dead arm as though it were selectable: {out}"
        );
        assert!(out.contains("source=redis"), "{out}");
        assert!(out.contains("source=valkey"), "{out}");
        assert!(
            !out.contains("source=memcached"),
            "the dead arm has no selector to offer, so it must not appear as a candidate: {out}"
        );
    }

    /// Exactly one arm has data: `describe-recording` must describe it
    /// directly rather than presenting a one-choice "pick one" listing —
    /// this mirrors `open_source`'s own behavior (see
    /// `an_empty_arm_with_the_same_labels_does_not_shadow_the_one_with_data`),
    /// so a run where only one endpoint ever reported does not suddenly
    /// require a selector just because the archive has more than one arm.
    #[test]
    fn describe_recording_with_a_single_live_arm_describes_it_directly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one-live.dendro");
        multi_recording(&path, &["redis", "valkey"], &[true, false]);

        let out = describe_recording_output(
            &path,
            &RecordingSelector::default(),
            SelectorSyntax::Flag("--recording"),
        )
        .expect("a single live arm resolves without a selector");
        assert!(
            out.contains("Recording Information"),
            "the ordinary single-recording format, not a listing: {out}"
        );
        assert!(
            !out.contains("Pick one") && !out.contains("recordings with data"),
            "must not present a choice when there is only one to make: {out}"
        );
    }

    /// An archive of several recordings NONE of which produced rows must be
    /// described as what it is, not as its first arm.
    ///
    /// The listing branch only ran when there was more than one candidate,
    /// and candidates exclude rowless arms — so an all-empty archive fell
    /// through and printed arm 0's `source`/`version` under
    /// "Recording Information", with nothing saying the file holds N
    /// recordings and no data at all. An agent reading that concludes it has
    /// one (mysteriously empty) recording rather than a capture where every
    /// endpoint reported nothing.
    #[test]
    fn describe_recording_reports_an_archive_whose_arms_are_all_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("both-empty.dendro");
        multi_recording(&path, &["redis", "valkey"], &[false, false]);

        let out = describe_recording_output(
            &path,
            &RecordingSelector::default(),
            SelectorSyntax::Flag("--recording"),
        )
        .expect("describing is not an error — the file is readable");
        assert!(
            !out.contains("Recording Information"),
            "must not describe arm 0 as though it were the whole file: {out}"
        );
        assert!(out.contains("2 recordings"), "{out}");
        assert!(
            out.contains("produced any rows"),
            "must say why there is nothing to analyze: {out}"
        );
        assert!(
            !out.contains("to analyze that recording"),
            "and must not invite an analysis of a recording that holds nothing: {out}"
        );
        assert!(
            out.contains("source=redis") && out.contains("source=valkey"),
            "and name them: {out}"
        );
    }

    /// A listing with no selectors in it must not close by telling the caller
    /// to use one.
    ///
    /// Two recordings carrying identical labels are both unselectable, so
    /// `describe_candidates` emits no "select with:" line at all — and the
    /// closing sentence ("Run any tool with one of the selectors above")
    /// then points at nothing. This got MORE reachable once a subset label
    /// set became unselectable too.
    #[test]
    fn a_listing_with_no_selectors_does_not_promise_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dup.dendro");
        multi_recording(&path, &["redis", "redis"], &[true, true]);

        let out = describe_recording_output(
            &path,
            &RecordingSelector::default(),
            SelectorSyntax::Flag("--recording"),
        )
        .expect("a listing, not an error");
        assert!(
            !out.contains("select with:"),
            "identical labels leave nothing to offer: {out}"
        );
        assert!(
            !out.contains("selectors above"),
            "so it must not tell the caller to use one: {out}"
        );
        assert!(
            out.contains("cannot be selected by labels"),
            "it must say so plainly instead: {out}"
        );
        assert!(
            out.contains("--ab baseline=0 experiment=1"),
            "and say how to label them: {out}"
        );
    }

    /// A selected arm is an agent's recording only by the evidence it
    /// carries. These arms have a `source` other than `rezolus`, no identity
    /// layers and no agent self-telemetry, so they are not; the positive case
    /// is `an_agent_recording_with_a_chosen_source_judges_absence_through_the_cli_open`.
    #[test]
    fn a_selected_arm_without_agent_evidence_is_not_rezolus_native() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        multi_recording(&path, &["redis", "valkey"], &[true, true]);

        let sel = RecordingSelector::parse("--recording", ["source=redis".to_string()]).unwrap();
        let opened =
            open_selected_labeled(&path, &sel, SelectorSyntax::Flag("--recording"), false).unwrap();
        assert_eq!(
            opened.reader.source(),
            "redis",
            "fixture sanity: the arm really does report a non-rezolus source"
        );
        assert!(!opened.rezolus_native);
        assert_eq!(
            opened.provenance(),
            crate::analysis::extract::Provenance::FromMetadata
        );
    }

    #[test]
    fn the_recording_flag_parses_on_every_subcommand() {
        // Every tool must accept it. The one that does not is the one an
        // agent will reach for on the archive it cannot read.
        for (sub, extra) in [
            ("describe-recording", vec![]),
            ("describe-metrics", vec![]),
            ("detect-anomalies", vec![]),
            ("extract-features", vec![]),
            ("query", vec!["cpu_cycles"]),
            ("analyze-correlation", vec!["a", "b"]),
        ] {
            let mut argv = vec!["mcp", sub, "f.rez", "--recording", "source=redis"];
            argv.extend(extra);
            let m = command()
                .try_get_matches_from(&argv)
                .unwrap_or_else(|e| panic!("{sub} must accept --recording: {e}"));
            let cfg = Config::try_from(m).unwrap();
            // Compared against the parsed selector rather than rendered text:
            // `Display` is deliberately not the pasteable form (see
            // `as_flags`), so asserting on `to_string()` would quietly make a
            // rendering choice part of this test's contract.
            assert_eq!(
                cfg.recording,
                RecordingSelector::parse("--recording", ["source=redis".to_string()]).unwrap(),
                "for {sub}"
            );
        }
    }

    /// Reading the selector must not panic for a subcommand that never
    /// declared it.
    ///
    /// `get_many` panics on an unknown arg id, and the lookup runs for
    /// whatever subcommand matched — so the first analysis subcommand added
    /// without `recording_arg()` would abort the process inside clap instead
    /// of running, or erroring, like every other bad invocation.
    #[test]
    fn a_subcommand_without_the_flag_does_not_panic() {
        // The real command plus one subcommand whose author forgot
        // `recording_arg()` — the mistake this guards against.
        let m = command()
            .subcommand(clap::Command::new("future-tool"))
            .try_get_matches_from(["mcp", "future-tool"])
            .unwrap();
        let cfg = Config::try_from(m).expect("an unknown subcommand is not a parse failure");
        assert!(
            cfg.recording.is_empty(),
            "no --recording declared means no selector"
        );
    }

    /// A missing file reads the same from both front ends.
    ///
    /// The server pre-checked `exists()` and said "Recording file not found";
    /// the CLI had no such check and surfaced whatever the parquet decoder
    /// made of it ("No such file or directory (os error 2)"). One check, in
    /// the shared opener, so a typo'd path is diagnosed the same way
    /// wherever it is typed.
    #[test]
    fn a_missing_file_says_so_rather_than_failing_in_the_decoder() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.rez");
        let msg = match open_source_selected(&missing, &RecordingSelector::default()) {
            Ok(_) => panic!("a missing file cannot open"),
            Err(e) => e.to_string(),
        };
        assert!(
            msg.contains("Recording file not found"),
            "must name the real problem, not the decoder's view of it: {msg}"
        );
        assert!(msg.contains("nope.rez"), "and the path: {msg}");
    }

    #[test]
    fn a_recording_flag_without_an_equals_is_rejected() {
        let m = command()
            .try_get_matches_from(["mcp", "describe-recording", "f.rez", "--recording", "redis"])
            .unwrap();
        assert!(Config::try_from(m).is_err());
    }

    /// Repeating the flag ANDs the pairs; it does not overwrite.
    ///
    /// `parse` refuses a repeated KEY, so an `ArgAction::Set` here would not
    /// merely lose a pair — it would silently narrow a two-label selector to
    /// its last label, which can then resolve to a recording the caller never
    /// named.
    #[test]
    fn the_recording_flag_accumulates_when_repeated() {
        let m = command()
            .try_get_matches_from([
                "mcp",
                "describe-recording",
                "f.rez",
                "--recording",
                "host=web-01",
                "--recording",
                "source=redis",
            ])
            .unwrap();
        let cfg = Config::try_from(m).unwrap();
        assert_eq!(
            cfg.recording,
            RecordingSelector::parse(
                "--recording",
                ["host=web-01".to_string(), "source=redis".to_string()]
            )
            .unwrap()
        );
    }

    /// Server mode must REJECT the flag, not accept and ignore it.
    ///
    /// The stdio server takes a selector per tool call, so a process-wide
    /// `--recording` would apply to nothing. Clap rejects it today only
    /// because the flag is declared per subcommand; pinned here so nobody
    /// hoists it to the top level, where it would parse cleanly and then be
    /// consulted by no one.
    #[test]
    fn the_recording_flag_is_not_accepted_without_a_subcommand() {
        assert!(command()
            .try_get_matches_from(["mcp", "--recording", "source=redis"])
            .is_err());
    }

    /// `--export-dir` went with `export_query` (6.x writes `.dendro` only);
    /// the server and `install` both refuse it as an unknown argument.
    #[test]
    fn the_export_dir_flag_is_refused() {
        for argv in [
            vec!["mcp", "--export-dir", "/tmp"],
            vec!["mcp", "install", "--export-dir", "/tmp"],
        ] {
            let err = command().try_get_matches_from(&argv).unwrap_err();
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{argv:?}"
            );
        }
    }

    // ── recording attribution (issue #1195) ─────────────────────────────────

    /// Deliberately not a bare pass-through assertion: a recording that
    /// predates agent-version capture must SAY the version is unknown. The
    /// bug this replaces rendered `Rezolus Version:` with nothing after it,
    /// which reads as a broken formatter rather than as a missing fact.
    #[test]
    fn an_absent_version_is_named_rather_than_left_blank() {
        let store = metriken_query::MemoryStore::builder()
            .source("rezolus")
            .sampling_interval_ms(1000)
            .build();
        let out = format_recording_info("old.parquet", &store);
        assert!(
            !out.contains("Rezolus Version: \n"),
            "an empty version must not render as a bare label: {out}"
        );
        assert!(out.contains("Rezolus Version: unknown"), "{out}");
    }

    #[test]
    fn a_captured_version_is_rendered() {
        let store = metriken_query::MemoryStore::builder()
            .source("rezolus")
            .version("5.20.1-alpha.0")
            .sampling_interval_ms(1000)
            .build();
        let out = format_recording_info("new.rez", &store);
        assert!(out.contains("Rezolus Version: 5.20.1-alpha.0"), "{out}");
    }

    #[test]
    fn accelerator_driver_folds_identical_devices_and_counts_them() {
        let json = r#"{"os":"linux","kernel":"6.8.0","arch":"x86_64","gpus":[
            {"index":0,"vendor":"nvidia","driver":"570.86.15"},
            {"index":1,"vendor":"nvidia","driver":"570.86.15"}
        ]}"#;
        assert_eq!(
            accelerator_driver_line(json).as_deref(),
            Some("nvidia 570.86.15 (2 devices)")
        );
    }

    /// A host whose GPUs disagree about their driver is exactly the case the
    /// line exists for, so the pairs stay distinct instead of folding to the
    /// first one seen.
    #[test]
    fn accelerator_driver_keeps_disagreeing_devices_apart() {
        let json = r#"{"gpus":[
            {"index":0,"vendor":"nvidia","driver":"570.86.15"},
            {"index":1,"vendor":"amd","driver":"6.8.5"}
        ]}"#;
        assert_eq!(
            accelerator_driver_line(json).as_deref(),
            Some("nvidia 570.86.15; amd 6.8.5")
        );
    }

    /// `describe_recording` lists the recorded block devices, with what
    /// `nvme list` shows except namespace usage, and leaves out a field the
    /// agent could not read.
    #[test]
    fn storage_is_listed_from_systeminfo() {
        let store = metriken_query::MemoryStore::builder()
            .source("rezolus")
            .sampling_interval_ms(1000)
            .build();
        store.set_metadata(
            crate::parquet_metadata::KEY_SYSTEMINFO,
            r#"{"os":"linux","storage":[
                {"name":"nvme0n1","controller":"nvme0","generic":"ng0n1","transport":"pcie",
                 "model":"Example NVMe SSD","serial":"EXAMPLE0001","firmware":"1.0.0","nsid":1,
                 "size_bytes":4000787030016,"logical_block_size":4096,"physical_block_size":4096,
                 "rotational":false,"scheduler":"none",
                 "partitions":[{"name":"nvme0n1p1","number":1,"size_bytes":536870912,
                                "mounts":[{"mountpoint":"/boot/efi","fstype":"vfat"}]}]},
                {"name":"dm-0","dm_name":"vg0-data","slaves":["nvme0n1p2","nvme1n1p2"],
                 "mounts":[{"mountpoint":"/","fstype":"xfs"}],"mounts_omitted":40},
                {"name":"vdb","size_bytes":1073741824}
            ]}"#,
        );
        let out = format_recording_info("run.dendro", &store);
        assert!(out.contains("\nStorage:\n"), "{out}");
        assert!(
            out.contains(
                "  nvme0n1: Example NVMe SSD, 4.00 TB, nsid 1, LBA 4096 B, firmware 1.0.0, \
                 serial EXAMPLE0001, controller nvme0, pcie, generic ng0n1, non-rotational, \
                 scheduler none\n"
            ),
            "{out}"
        );
        assert!(
            out.contains("    nvme0n1p1: 536.87 MB, mounted /boot/efi (vfat)"),
            "{out}"
        );
        assert!(
            out.contains(
                "  dm-0: dm vg0-data, on nvme0n1p2 nvme1n1p2, \
                 mounted / (xfs), and 40 more not recorded\n"
            ),
            "{out}"
        );
        assert!(out.ends_with("  vdb: 1.07 GB"), "{out}");
    }

    /// A recording made before storage was recorded still describes, with
    /// no storage block.
    #[test]
    fn a_recording_without_storage_has_no_storage_block() {
        let store = metriken_query::MemoryStore::builder()
            .source("rezolus")
            .sampling_interval_ms(1000)
            .build();
        store.set_metadata(
            crate::parquet_metadata::KEY_SYSTEMINFO,
            r#"{"os":"linux","kernel":"6.8.0","cpus":4}"#,
        );
        let out = format_recording_info("old.dendro", &store);
        assert!(out.contains("Recording Information"), "{out}");
        assert!(!out.contains("Storage"), "{out}");
        assert_eq!(storage_block(r#"{"storage":[]}"#), None);
        assert_eq!(storage_block("not json"), None);
    }

    #[test]
    fn accelerator_driver_is_absent_without_one_to_report() {
        // No GPUs at all, a GPU that reports no driver, an empty driver
        // string, and systeminfo that is not JSON.
        assert_eq!(accelerator_driver_line(r#"{"os":"linux","gpus":[]}"#), None);
        assert_eq!(
            accelerator_driver_line(r#"{"gpus":[{"index":0,"vendor":"apple"}]}"#),
            None
        );
        assert_eq!(
            accelerator_driver_line(r#"{"gpus":[{"index":0,"vendor":"apple","driver":""}]}"#),
            None
        );
        assert_eq!(accelerator_driver_line("not json"), None);
    }
}
