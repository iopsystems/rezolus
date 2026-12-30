//! Whether a recording's row timestamps disagree with the wall clock of the
//! host that stamped them: the clock was stepped after the producer started.
//!
//! A producer stamps a row `anchor + monotonic elapsed`, where `anchor` is the
//! wall clock read once when the process started (metriken's
//! `epoch::anchored_now`). Each row also carries its `wall_offset`, the wall
//! clock read at the row minus that timestamp, so `ts + wall_offset` is the
//! wall clock at the row. At the anchor the offset is zero. A step of the wall
//! clock afterwards (a time daemon correcting a clock that was wrong at boot,
//! or a manual set) moves the offset and never a timestamp: the timestamps keep
//! the clock's original error until the producer restarts. So does a suspend,
//! which stops the monotonic clock and not the wall clock.
//!
//! The archive keeps the offsets as the catalog's `clock_offsets`: one
//! observation per seal batch, the newest sealed row's own `(ts, wall_offset)`
//! (dendro's `seal_batch`), plus the last tick's at finalize. Rows not yet
//! sealed carry theirs in the `wal` table. [`observations`] reads both, without
//! decoding a segment, and [`ClockOffsets::warning`] words what they show.
//!
//! One function for every reader: `mcp describe-recording` calls it, and a
//! viewer can call it over the archive bytes it holds (dendro's
//! `Archive::open_bytes`) with its recording's sources.

use dendro::archive::Archive;
use metriken_storage::process::SourceInfo;

/// The size of offset worth a warning: 100 ms.
///
/// Below it nothing is said. On Linux the monotonic clock is slewed with the
/// wall clock, so between steps the offset moves by no more than the gap
/// between the two clock reads (the committed recordings show 0.84 µs on Linux
/// and 23.5 µs on macOS). A time daemon steps rather than slews only past its
/// own threshold: 128 ms for ntpd, 1 s by chrony's usual `makestep`, so every
/// daemon step is at or above this. And 100 ms is a tenth of the default
/// one-second sampling interval, below which a join of two hosts' rows by
/// time lands on the same rows anyway.
pub const WARN_OFFSET_NS: u64 = 100_000_000;

/// A recording's clock observations, summarized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockOffsets {
    /// How many observations there are.
    pub observations: usize,
    /// The observation of largest magnitude, `(ts, offset_ns)`; the newest
    /// such on a tie.
    pub largest: (u64, i64),
    /// The newest observation, `(ts, offset_ns)`.
    pub latest: (u64, i64),
}

impl ClockOffsets {
    /// The summary of `observations` (`(ts, offset_ns)`, any order); `None`
    /// when there are none.
    pub fn of(observations: &[(u64, i64)]) -> Option<Self> {
        let latest = *observations.iter().max_by_key(|(ts, _)| *ts)?;
        let largest = *observations
            .iter()
            .max_by_key(|(ts, offset)| (offset.unsigned_abs(), *ts))?;
        Some(Self {
            observations: observations.len(),
            largest,
            latest,
        })
    }

    /// Whether any observation reaches [`WARN_OFFSET_NS`].
    pub fn stepped(&self) -> bool {
        self.largest.1.unsigned_abs() >= WARN_OFFSET_NS
    }

    /// The warning for a recording whose clock was stepped after its producer
    /// started, or `None` when no observation reaches [`WARN_OFFSET_NS`].
    pub fn warning(&self) -> Option<String> {
        if !self.stepped() {
            return None;
        }
        let (largest_ts, largest) = self.largest;
        let (latest_ts, latest) = self.latest;
        let direction = if largest > 0 { "behind" } else { "ahead of" };
        let latest_part = if self.latest == self.largest {
            String::new()
        } else {
            format!(
                ", and {} at the newest, {}",
                seconds(latest),
                time(latest_ts)
            )
        };
        Some(format!(
            "row timestamps are up to {} {direction} the wall clock of the host that stamped \
             them: the offset (wall clock minus row timestamp) was {} at {}{latest_part} \
             ({} observations). The clock was stepped (or the host suspended) after the \
             producer started, and timestamps keep the error from then until it restarts. \
             Before lining this recording up with another host's by time, add the offset: \
             a row's wall-clock time is its timestamp plus the offset in force at it.",
            seconds(largest.abs()).trim_start_matches('+'),
            seconds(largest),
            time(largest_ts),
            self.observations,
        ))
    }
}

/// The clock observations of a recording made of `sources` (its reader's
/// [`ArchiveReader::sources`](metriken_storage::reader::ArchiveReader::sources)),
/// read from `archive`, oldest first, one per timestamp:
///
/// - every `clock_offsets` row of each source;
/// - each row still in the source's `wal` table, which no seal has observed
///   yet;
/// - for each stream whose newest segment ends after the source's newest
///   `clock_offsets` row, that segment's row of largest offset and its last
///   row, from its `:wall_offset` column. A seal writes the batch's
///   observation in the same transaction, so such a segment is one sealed
///   without one: the live tail a copy (`recording snapshot`, a hindsight
///   snapshot, Save as Report) encodes on the way across. Only those
///   segments are decoded, and only those two columns.
///
/// A source is found by its catalog position, and skipped when the source at
/// that position carries a different uuid than the reader read.
pub fn observations(archive: &Archive, sources: &[SourceInfo]) -> Result<Vec<(u64, i64)>, String> {
    let err = |e: dendro::Error| e.to_string();
    let catalog = archive.read_sources().map_err(err)?;
    let mut out = std::collections::BTreeMap::new();
    for info in sources {
        let Some(source) = catalog.get(info.catalog_index) else {
            continue;
        };
        if info.uuid.is_some() && source.uuid.is_some() && info.uuid != source.uuid {
            continue;
        }
        let ts = |t: i64| u64::try_from(t).ok();
        let observed = archive.read_clock_offsets(source.id).map_err(err)?;
        let newest = observed.iter().map(|(t, _)| *t).max();
        for (t, offset) in observed {
            if let Some(t) = ts(t) {
                out.entry(t).or_insert(offset);
            }
        }
        for stream in archive.all_streams(source.id).map_err(err)? {
            let segments = archive.read_segment_meta(source.id, &stream).map_err(err)?;
            if let Some((seq, meta)) = segments.last() {
                if newest.is_none_or(|n| meta.last_ts > n) {
                    let bytes = archive
                        .read_segment_bytes(source.id, &stream, *seq)
                        .map_err(err)?;
                    for (t, offset) in bytes
                        .map(segment_extremes)
                        .transpose()?
                        .into_iter()
                        .flatten()
                    {
                        out.entry(t).or_insert(offset);
                    }
                }
            }
            for row in archive.live_wal(source.id, &stream).map_err(err)? {
                if let Some(t) = ts(row.ts) {
                    out.entry(t).or_insert(row.wall_offset);
                }
            }
        }
    }
    Ok(out.into_iter().collect())
}

/// A segment's row of largest `wall_offset` magnitude and its last row, as
/// `(ts, offset)`; nothing for a segment without the `:wall_offset` column
/// (one written before it existed).
fn segment_extremes(bytes: Vec<u8>) -> Result<Vec<(u64, i64)>, String> {
    use arrow::array::{Array, Int64Array, UInt64Array};
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    use parquet::arrow::ProjectionMask;
    let err = |e: &dyn std::fmt::Display| e.to_string();
    let builder =
        ParquetRecordBatchReaderBuilder::try_new(bytes::Bytes::from(bytes)).map_err(|e| err(&e))?;
    let schema = builder.parquet_schema();
    let wanted = [metriken_storage::table::WALL_OFFSET_COLUMN, "timestamp"];
    let indices: Vec<usize> = (0..schema.num_columns())
        .filter(|&i| wanted.contains(&schema.column(i).name()))
        .collect();
    if indices.len() != wanted.len() {
        return Ok(Vec::new());
    }
    let mask = ProjectionMask::leaves(schema, indices);
    let reader = builder.with_projection(mask).build().map_err(|e| err(&e))?;
    let mut largest: Option<(u64, i64)> = None;
    let mut last: Option<(u64, i64)> = None;
    for batch in reader {
        let batch = batch.map_err(|e| err(&e))?;
        let column = |name: &str| batch.column_by_name(name).cloned();
        let (Some(ts), Some(offsets)) = (
            column("timestamp"),
            column(metriken_storage::table::WALL_OFFSET_COLUMN),
        ) else {
            return Ok(Vec::new());
        };
        let (Some(ts), Some(offsets)) = (
            ts.as_any().downcast_ref::<UInt64Array>(),
            offsets.as_any().downcast_ref::<Int64Array>(),
        ) else {
            return Ok(Vec::new());
        };
        for i in 0..ts.len() {
            if ts.is_null(i) || offsets.is_null(i) {
                continue;
            }
            let row = (ts.value(i), offsets.value(i));
            if largest.is_none_or(|(_, o)| row.1.unsigned_abs() > o.unsigned_abs()) {
                largest = Some(row);
            }
            if last.is_none_or(|(t, _)| row.0 >= t) {
                last = Some(row);
            }
        }
    }
    Ok(largest.into_iter().chain(last).collect())
}

/// [`ClockOffsets`] of the recording made of `sources` in `archive`; `None`
/// when it has no observation (a recording made before offsets were kept, or
/// a Prometheus scrape converted from a 5.x archive).
pub fn offsets(archive: &Archive, sources: &[SourceInfo]) -> Result<Option<ClockOffsets>, String> {
    Ok(ClockOffsets::of(&observations(archive, sources)?))
}

fn seconds(ns: i64) -> String {
    format!("{:+.3} s", ns as f64 / 1e9)
}

fn time(ts: u64) -> String {
    i64::try_from(ts)
        .map(|ns| {
            chrono::DateTime::from_timestamp_nanos(ns)
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        })
        .unwrap_or_else(|_| format!("{ts} ns"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_700_000_000_000_000_000;

    #[test]
    fn no_observations_say_nothing() {
        assert_eq!(ClockOffsets::of(&[]), None);
    }

    #[test]
    fn offsets_below_the_threshold_say_nothing() {
        let c = ClockOffsets::of(&[(T, 840), (T + 1, -23_500), (T + 2, 99_999_999)]).unwrap();
        assert!(!c.stepped());
        assert_eq!(c.warning(), None);
    }

    #[test]
    fn a_forward_step_reads_as_timestamps_behind() {
        let c = ClockOffsets::of(&[(T, 0), (T + 60_000_000_000, 49_000_000_000)]).unwrap();
        assert_eq!(c.largest, (T + 60_000_000_000, 49_000_000_000));
        assert_eq!(c.latest, c.largest);
        let w = c.warning().unwrap();
        assert!(
            w.starts_with("row timestamps are up to 49.000 s behind"),
            "{w}"
        );
        assert!(
            w.contains("was +49.000 s at 2023-11-14T22:14:20.000Z (2 observations)"),
            "{w}"
        );
        assert!(!w.contains("at the newest"), "{w}");
    }

    #[test]
    fn a_backward_step_reads_as_timestamps_ahead_and_names_the_newest() {
        // Stepped back, then the producer restarted (offsets near zero again).
        let c = ClockOffsets::of(&[(T, -2_000_000_000), (T + 1_000_000_000, 5)]).unwrap();
        let w = c.warning().unwrap();
        assert!(
            w.starts_with("row timestamps are up to 2.000 s ahead of"),
            "{w}"
        );
        assert!(w.contains("was -2.000 s at"), "{w}");
        assert!(w.contains("and +0.000 s at the newest"), "{w}");
    }
}
