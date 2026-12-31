//! `describe-recording`'s clock section: a recording whose row timestamps and
//! host wall clock disagree by 100 ms or more (`rez::clock`), for example
//! because the clock was stepped after the producer started.
//!
//! Said only when a recording shows it. `clock_sync` cannot: after the step it
//! reads synchronized.

use metriken_storage::process::SourceInfo;

/// One recording `describe-recording` describes, and the archive sources it
/// is read from.
#[derive(Clone, Debug)]
pub(crate) struct RecordingSources {
    /// How a combined read names the recording
    /// ([`super::sampler_health::recording_name`]); empty otherwise.
    pub name: String,
    pub sources: Vec<SourceInfo>,
}

/// The sources of `reader`, under `name`.
pub(crate) fn sources_of(name: String, reader: &crate::rez_reader::RezReader) -> RecordingSources {
    RecordingSources {
        name,
        sources: reader.sources().to_vec(),
    }
}

/// The clock section for `recordings` of the archive at `file`, or an empty
/// string when none of them reaches `rez::clock::WARN_OFFSET_NS`. With
/// `combined`, each line names its recording.
///
/// An archive or a recording whose offsets cannot be read gets a line saying
/// so: no section would read as a clock that agrees.
pub(crate) fn format_clock(
    file: &std::path::Path,
    recordings: &[RecordingSources],
    combined: bool,
) -> String {
    if recordings.iter().all(|r| r.sources.is_empty()) {
        return String::new();
    }
    let unreadable = |e: &dyn std::fmt::Display| format!("clock offsets could not be read: {e}");
    let lines: Vec<String> = match dendro::archive::Archive::open(file) {
        Err(e) => vec![format!("- {}\n", unreadable(&e))],
        Ok(archive) => recordings
            .iter()
            .filter_map(|rec| {
                let line = match rez::clock::offsets(&archive, &rec.sources) {
                    Err(e) => unreadable(&e),
                    Ok(offsets) => offsets?.warning()?,
                };
                Some(if combined {
                    format!("- [{}] {line}\n", rec.name)
                } else {
                    format!("- {line}\n")
                })
            })
            .collect(),
    };
    if lines.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n\nClock\n=====\n");
    out.extend(lines);
    out.truncate(out.trim_end().len());
    out
}
