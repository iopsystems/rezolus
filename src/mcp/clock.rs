//! `describe-recording`'s clock section: a recording whose clock was stepped
//! after its producer started (`rez::clock`), whose row timestamps are off
//! the wall clock by the step until the producer restarts.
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
/// An archive whose catalog cannot be read gets no section: the open that
/// came before has already read it, so this would only fail on a file
/// replaced in between, and the rest of the description stands without it.
pub(crate) fn format_clock(
    file: &std::path::Path,
    recordings: &[RecordingSources],
    combined: bool,
) -> String {
    if recordings.iter().all(|r| r.sources.is_empty()) {
        return String::new();
    }
    let Ok(archive) = dendro::archive::Archive::open(file) else {
        return String::new();
    };
    let lines: Vec<String> = recordings
        .iter()
        .filter_map(|rec| {
            let warning = rez::clock::offsets(&archive, &rec.sources)
                .ok()??
                .warning()?;
            Some(if combined {
                format!("- [{}] {warning}\n", rec.name)
            } else {
                format!("- {warning}\n")
            })
        })
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n\nClock\n=====\n");
    out.extend(lines);
    out.truncate(out.trim_end().len());
    out
}
