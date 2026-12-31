//! Whether a recording's row timestamps disagree with the wall clock of the
//! host that stamped them.
//!
//! A producer stamps a row `anchor + monotonic elapsed`, where `anchor` is the
//! wall clock read once when the process started (metriken's
//! `epoch::anchored_now`). Each row also carries its `wall_offset`, the wall
//! clock read at the row minus that timestamp, so `ts + wall_offset` is the
//! wall clock at the row. At the anchor the offset is zero. A step of the wall
//! clock afterwards (a time daemon correcting a clock that was wrong when the
//! producer started, or a manual set) moves the offset and never a timestamp.
//! A suspend moves it too, since it stops the monotonic clock and not the wall
//! clock; and on macOS, where `Instant` is `CLOCK_UPTIME_RAW` and is not
//! slewed, the two clocks drift apart by some ppm in normal running. Every row
//! of one producer process shares its anchor, so a clock that was wrong when
//! the process started leaves every row of it wrong, also those before the
//! step that corrected the clock, whose own offset reads 0. For a Prometheus
//! scrape the recorder stamps the rows, so the offset is the recorder host's,
//! not the exporter's.
//!
//! The archive keeps the offsets as the catalog's `clock_offsets`: one
//! observation per seal batch, the newest sealed row's own `(ts, wall_offset)`
//! (dendro's `seal_batch`), plus the last tick's at finalize. Rows not yet
//! sealed carry theirs in the `wal` table. [`observations`] reads both, and
//! decodes one segment of a source whose newest rows a copy sealed without an
//! observation; [`ClockOffsets::warning`] words what they show.
//!
//! One function for every reader: `mcp describe-recording` calls it, and a
//! viewer can call it over the archive bytes it holds (dendro's
//! `Archive::open_bytes`) with its recording's sources.

use dendro::archive::Archive;
use metriken_storage::process::SourceInfo;

/// The size of offset worth a warning: 100 ms.
///
/// 100 ms is above the noise of the two clock reads (the committed recordings
/// show offsets of 0.84 µs on Linux and 23.5 µs on macOS) and below the
/// default step threshold of ntpd (128 ms) and the common chrony
/// `makestep 1.0 3`. A smaller step, which `phc2sys` can make, is not
/// reported. On macOS, drift of 5 to 14 ppm reaches it after 2 to 6 hours of
/// running; that disagreement is real and is reported.
pub const WARN_OFFSET_NS: u64 = 100_000_000;

/// What to do about the disagreement, by cause.
const ADVICE: &str = "What to add before comparing this recording with another host's by time \
    depends on the cause. If a step corrected a clock that was wrong when the producer started, \
    add the offset after the last step to every row of that producer process, including rows \
    before the step. If the host was suspended or its VM paused, add to the rows after each \
    suspend the offset observed after it; rows before the first need nothing. If the two clocks \
    drifted apart (macOS), add to each row the offset observed nearest to it. If the clock was \
    stepped away from the right time, add nothing. Rows of a producer started after the step \
    need nothing. `rezolus recording metadata --json` lists the observations in the catalog \
    (`clock_offsets`); rows not yet sealed and a snapshot's copied tail are not in it.";

/// A recording's clock observations, summarized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockOffsets {
    /// How many observations there are.
    pub observations: usize,
    /// The oldest observation that reaches [`WARN_OFFSET_NS`], `(ts,
    /// offset_ns)`; `None` when none does.
    pub first_over: Option<(u64, i64)>,
    /// The observation of largest magnitude, `(ts, offset_ns)`; the newest
    /// such on a tie.
    pub largest: (u64, i64),
    /// The newest observation, `(ts, offset_ns)`.
    pub latest: (u64, i64),
    /// The first and last row of the recording, in nanoseconds, when known:
    /// an observation outside it (a ranged hindsight dump keeps every
    /// observation) is said to be.
    pub span: Option<(u64, u64)>,
}

impl ClockOffsets {
    /// The summary of `observations` (`(ts, offset_ns)`, any order), with no
    /// span; `None` when there are none.
    pub fn of(observations: &[(u64, i64)]) -> Option<Self> {
        let latest = *observations.iter().max_by_key(|(ts, _)| *ts)?;
        let largest = *observations
            .iter()
            .max_by_key(|(ts, offset)| (offset.unsigned_abs(), *ts))?;
        let first_over = observations
            .iter()
            .filter(|(_, offset)| offset.unsigned_abs() >= WARN_OFFSET_NS)
            .min_by_key(|(ts, _)| *ts)
            .copied();
        Some(Self {
            observations: observations.len(),
            first_over,
            largest,
            latest,
            span: None,
        })
    }

    /// Whether any observation reaches [`WARN_OFFSET_NS`].
    pub fn stepped(&self) -> bool {
        self.first_over.is_some()
    }

    /// The warning for a recording whose row timestamps and host wall clock
    /// disagree by [`WARN_OFFSET_NS`] or more, or `None` when no observation
    /// reaches it.
    pub fn warning(&self) -> Option<String> {
        let (first_ts, _) = self.first_over?;
        let (largest_ts, largest) = self.largest;
        let (latest_ts, latest) = self.latest;
        // Named apart only when it reads differently from the newest.
        let largest_part = if seconds(largest) == seconds(latest) {
            String::new()
        } else {
            format!(
                ", was {} at its largest, {}",
                seconds(largest),
                self.when(largest_ts)
            )
        };
        Some(format!(
            "row timestamps and the host's wall clock disagree by up to {:.3} s: the offset \
             (wall clock minus row timestamp) reached {} ms by {}{largest_part}, and was {} at \
             the newest observation, {} ({} observations). {ADVICE}",
            largest.unsigned_abs() as f64 / 1e9,
            WARN_OFFSET_NS / 1_000_000,
            self.when(first_ts),
            seconds(latest),
            self.when(latest_ts),
            self.observations,
        ))
    }

    /// `ts` as RFC 3339, saying so when it is outside [`Self::span`].
    fn when(&self, ts: u64) -> String {
        let note = match self.span {
            Some((_, last)) if ts > last => " (observed after this recording's last row)",
            Some((first, _)) if ts < first => " (observed before this recording's first row)",
            _ => "",
        };
        format!("{}{note}", time(ts))
    }
}

/// The clock observations of a recording made of `sources` (its reader's
/// [`ArchiveReader::sources`](metriken_storage::reader::ArchiveReader::sources)),
/// read from `archive`, oldest first, one per timestamp:
///
/// - every `clock_offsets` row of each source;
/// - each row still in the source's `wal` table, which no seal has observed
///   yet;
/// - when some stream's newest segment ends after the source's newest
///   `clock_offsets` row, the row of largest offset, the oldest row reaching
///   [`WARN_OFFSET_NS`] and the last row of one such segment, from its
///   `:wall_offset` column. A seal writes the batch's observation in the same
///   transaction, so such a segment is one sealed without one: the live tail
///   a copy (`recording snapshot`, a hindsight snapshot, Save as Report)
///   encodes on the way across. Rows of one tick carry one offset, so one
///   segment is decoded per source: the one that ends last, and of those the
///   one with most ticks. An offset that came and went on ticks that stream
///   skipped is not seen.
///
/// A long table's occupants stream is not read: its segments have no
/// `:wall_offset` column.
///
/// A source is found by its catalog position, and skipped when the source at
/// that position carries a different uuid than the reader read.
pub fn observations(archive: &Archive, sources: &[SourceInfo]) -> Result<Vec<(u64, i64)>, String> {
    Ok(read(archive, sources)?.0)
}

/// [`observations`], and the first and last row of those sources. Both come
/// from `archive`, and each source's observations are read before its rows,
/// so a row written meanwhile cannot leave an observation after the last row.
#[allow(clippy::type_complexity)]
fn read(
    archive: &Archive,
    sources: &[SourceInfo],
) -> Result<(Vec<(u64, i64)>, Option<(u64, u64)>), String> {
    let err = |e: dendro::Error| e.to_string();
    let catalog = archive.read_sources().map_err(err)?;
    let mut out = std::collections::BTreeMap::new();
    let mut span: Option<(u64, u64)> = None;
    let mut cover = |first: Option<u64>, last: Option<u64>| {
        if let (Some(first), Some(last)) = (first, last) {
            span = Some(span.map_or((first, last), |(a, b)| (a.min(first), b.max(last))));
        }
    };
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
        // The stream whose newest segment a copy sealed without an
        // observation, by (last_ts, rows), and that segment's seq.
        let mut unobserved: Option<((i64, u64), String, u64)> = None;
        for stream in archive.all_streams(source.id).map_err(err)? {
            if metriken_storage::occupants::table_of(&stream).is_some() {
                continue;
            }
            let segments = archive.read_segment_meta(source.id, &stream).map_err(err)?;
            for (_, meta) in &segments {
                cover(ts(meta.first_ts), ts(meta.last_ts));
            }
            if let Some((seq, meta)) = segments.last() {
                let key = (meta.last_ts, meta.rows);
                if newest.is_none_or(|n| meta.last_ts > n)
                    && unobserved.as_ref().is_none_or(|(k, _, _)| key > *k)
                {
                    unobserved = Some((key, stream.clone(), *seq));
                }
            }
            for row in archive.live_wal(source.id, &stream).map_err(err)? {
                cover(ts(row.ts), ts(row.ts));
                if let Some(t) = ts(row.ts) {
                    out.entry(t).or_insert(row.wall_offset);
                }
            }
        }
        if let Some((_, stream, seq)) = unobserved {
            let bytes = archive
                .read_segment_bytes(source.id, &stream, seq)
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
    Ok((out.into_iter().collect(), span))
}

/// A segment's row of largest `wall_offset` magnitude, its oldest row
/// reaching [`WARN_OFFSET_NS`] and its last row, as `(ts, offset)`; nothing
/// for a segment without the `:wall_offset` column (one written before it
/// existed).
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
    let mut first_over: Option<(u64, i64)> = None;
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
            if row.1.unsigned_abs() >= WARN_OFFSET_NS && first_over.is_none_or(|(t, _)| row.0 < t) {
                first_over = Some(row);
            }
            if last.is_none_or(|(t, _)| row.0 >= t) {
                last = Some(row);
            }
        }
    }
    Ok(largest.into_iter().chain(first_over).chain(last).collect())
}

/// [`ClockOffsets`] of the recording made of `sources` in `archive`, with the
/// span of their rows; `None` when it has no observation (a recording
/// upgraded from a v2 `.rez` or a parquet file, which kept none).
pub fn offsets(archive: &Archive, sources: &[SourceInfo]) -> Result<Option<ClockOffsets>, String> {
    let (observations, span) = read(archive, sources)?;
    Ok(ClockOffsets::of(&observations).map(|c| ClockOffsets { span, ..c }))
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
    const S: u64 = 1_000_000_000;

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
    fn an_offset_of_exactly_the_threshold_is_warned_about() {
        let c = ClockOffsets::of(&[(T, 0), (T + S, 100_000_000)]).unwrap();
        assert_eq!(c.first_over, Some((T + S, 100_000_000)));
        let w = c.warning().unwrap();
        assert!(
            w.starts_with("row timestamps and the host's wall clock disagree by up to 0.100 s"),
            "{w}"
        );
        let c = ClockOffsets::of(&[(T, -100_000_000)]).unwrap();
        assert!(c.warning().is_some());
    }

    /// The main case: the clock was 49 s slow when the producer started and a
    /// daemon stepped it. The advice covers the rows before the step.
    #[test]
    fn a_forward_step_names_when_it_was_first_seen_and_how_to_correct() {
        let c = ClockOffsets::of(&[(T, 0), (T + 60 * S, 49_000_000_000)]).unwrap();
        assert_eq!(c.first_over, Some((T + 60 * S, 49_000_000_000)));
        assert_eq!(c.latest, c.largest);
        let w = c.warning().unwrap();
        assert_eq!(
            w,
            format!(
                "row timestamps and the host's wall clock disagree by up to 49.000 s: the offset \
                 (wall clock minus row timestamp) reached 100 ms by 2023-11-14T22:14:20.000Z, \
                 and was +49.000 s at the newest observation, 2023-11-14T22:14:20.000Z (2 \
                 observations). {ADVICE}"
            )
        );
    }

    /// Offsets that differ by nanoseconds read the same to the millisecond,
    /// and are said once.
    #[test]
    fn offsets_equal_at_the_printed_precision_are_said_once() {
        let c = ClockOffsets::of(&[
            (T, 49_000_000_123),
            (T + S, 49_000_000_456),
            (T + 2 * S, 49_000_000_001),
        ])
        .unwrap();
        assert_ne!(c.latest, c.largest);
        let w = c.warning().unwrap();
        assert!(!w.contains("at its largest"), "{w}");
        assert_eq!(w.matches("+49.000 s").count(), 1, "{w}");
    }

    #[test]
    fn a_producer_restarted_after_the_step_names_the_largest_and_the_newest() {
        // Stepped back, then the producer restarted (offsets near zero again).
        let c = ClockOffsets::of(&[(T, -2_000_000_000), (T + S, 5)]).unwrap();
        let w = c.warning().unwrap();
        assert!(
            w.starts_with("row timestamps and the host's wall clock disagree by up to 2.000 s"),
            "{w}"
        );
        assert!(
            w.contains(
                "reached 100 ms by 2023-11-14T22:13:20.000Z, was -2.000 s at its largest, \
                 2023-11-14T22:13:20.000Z, and was +0.000 s at the newest observation, \
                 2023-11-14T22:13:21.000Z"
            ),
            "{w}"
        );
    }

    #[test]
    fn an_observation_outside_the_span_says_so() {
        let mut c = ClockOffsets::of(&[(T, 0), (T + 5 * S, 49_000_000_000)]).unwrap();
        c.span = Some((T, T + 3 * S));
        let w = c.warning().unwrap();
        assert!(
            w.contains(
                "reached 100 ms by 2023-11-14T22:13:25.000Z (observed after this recording's \
                 last row)"
            ),
            "{w}"
        );
        c.span = Some((T + 6 * S, T + 9 * S));
        assert!(c
            .warning()
            .unwrap()
            .contains("(observed before this recording's first row)"));
        c.span = Some((T, T + 5 * S));
        assert!(!c.warning().unwrap().contains("(observed after"));
    }
}
