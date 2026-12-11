use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::legacy::Container;

/// What a filter keeps. `samplers` and `tables` select tables (a table is
/// kept when either names it); `metrics` selects series within the kept
/// tables. `flag` is how the host spells the table selection in messages
/// (`--samplers` for rezolus).
pub(super) struct Keep<'a> {
    pub(super) samplers: Option<&'a BTreeSet<String>>,
    pub(super) tables: Option<&'a BTreeSet<String>>,
    pub(super) metrics: Option<&'a BTreeSet<String>>,
    pub(super) flag: &'a str,
}

impl Keep<'_> {
    fn selects_tables(&self) -> bool {
        self.samplers.is_some() || self.tables.is_some()
    }

    /// Whether the table `table` is kept: every table when neither
    /// `samplers` nor `tables` is given, else one whose sampler (its name
    /// before the first `/`) is in `samplers`, or which is in `tables` or
    /// under a name there (`cpu` keeps `cpu/usage`).
    fn keeps_table(&self, table: &str) -> bool {
        if !self.selects_tables() {
            return true;
        }
        self.samplers
            .is_some_and(|keep| keep.contains(metriken_storage::table_sampler(table)))
            || self
                .tables
                .is_some_and(|keep| keep.iter().any(|name| table_is_under(table, name)))
    }
}

/// Whether `table` is `name` or a table under it (`name/...`).
fn table_is_under(table: &str, name: &str) -> bool {
    table
        .strip_prefix(name)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Returns the process exit status.
pub(super) fn run(host: &super::Host, args: &super::cli::FilterArgs) -> i32 {
    match run_inner(host, args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn run_inner(host: &super::Host, args: &super::cli::FilterArgs) -> Result<(), String> {
    let path = &args.file;
    let output = args.output.as_deref();
    let csv = |list: &Option<String>| -> Option<BTreeSet<String>> {
        list.as_ref().map(|list| {
            list.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
    };
    let samplers = csv(&args.samplers);
    let tables = csv(&args.tables);
    let metrics = metric_inputs(args)?;
    let (flag, noun) = (host.table_flag.flag(), host.table_flag.noun());
    ::rez::container::require_dendro(path, host.program)?;

    if samplers.is_none() && tables.is_none() && metrics.is_none() {
        return Err(format!(
            "filtering an archive requires {flag} <a,b,...> ({noun} to keep) \
             and/or --metrics <SELECTOR> / --metrics-file <PATH> (metric series to keep)"
        ));
    }

    let keep = Keep {
        samplers: samplers.as_ref(),
        tables: tables.as_ref(),
        metrics: metrics.as_ref(),
        flag,
    };
    filter(path, &keep, output, host.program)
        .map_err(|e| format!("failed to filter {}: {e}", path.display()))
}

/// CLI values may be a selector or the original comma-separated bare names.
/// A selector is passed intact to the PromQL parser, including its commas.
fn metric_inputs(args: &super::cli::FilterArgs) -> Result<Option<BTreeSet<String>>, String> {
    let mut inputs = BTreeSet::new();
    for value in &args.metrics {
        if value.contains('{') {
            inputs.insert(value.trim().to_string());
        } else {
            inputs.extend(
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            );
        }
    }
    if let Some(path) = &args.metrics_file {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read --metrics-file {}: {e}", path.display()))?;
        for (line, value) in content.lines().enumerate() {
            let value = value.trim();
            if value.is_empty() || value.starts_with('#') {
                continue;
            }
            MetricSelector::parse(value)
                .map_err(|e| format!("{}:{}: {e}", path.display(), line + 1))?;
            inputs.insert(value.to_string());
        }
    }
    Ok((!args.metrics.is_empty() || args.metrics_file.is_some()).then_some(inputs))
}

struct MetricSelector {
    input: String,
    names: BTreeSet<String>,
    bare: bool,
    labels: metriken_query::Labels,
    /// Whether any series matched, for the warning about a selector that
    /// matched nothing.
    matched: std::cell::Cell<bool>,
}

impl MetricSelector {
    fn parse(input: &str) -> Result<Self, String> {
        // A value with no `{` is a metric name, matched by `KeepMetrics`
        // as a name or a physical column name, and is not parsed as PromQL:
        // `restarts_api-1` and `nan` are column names PromQL refuses.
        if !input.contains('{') {
            return Ok(Self {
                input: input.to_string(),
                names: BTreeSet::from([input.to_string()]),
                bare: true,
                labels: metriken_query::Labels::default(),
                matched: std::cell::Cell::new(false),
            });
        }
        if let Some(op) = name_matcher_op(input) {
            return Err(format!(
                "invalid metric selector {input:?}: __name__ supports only =, not {op}; \
                 name the metric before the braces"
            ));
        }
        let labels = metriken_query::selector_filter(input)
            .map_err(|e| format!("invalid metric selector {input:?}: {e}"))?;
        let names = metriken_query::referenced_metrics(input)
            .map_err(|e| format!("invalid metric selector {input:?}: {e}"))?
            .into_iter()
            .collect();
        Ok(Self {
            input: input.to_string(),
            names,
            bare: false,
            labels,
            matched: std::cell::Cell::new(false),
        })
    }

    fn matches(&self, field: &arrow::datatypes::Field, labels: &metriken_query::Labels) -> bool {
        use dendro::rewrite::ColumnFilter;
        let name_matches = if self.bare {
            // A bare name also keeps a column whose physical name, or the
            // part before its first `:`, is the name.
            metriken_storage::KeepMetrics::new(&self.names).keep(field)
        } else {
            let name = field
                .metadata()
                .get("metric")
                .map(String::as_str)
                .unwrap_or_else(|| {
                    field
                        .name()
                        .strip_suffix(":buckets")
                        .unwrap_or(field.name())
                });
            self.names.is_empty() || self.names.contains(name)
        };
        name_matches && labels.matches(&self.labels)
    }
}

/// The operator of a `__name__` matcher other than `=` in `selector`, if
/// there is one, read from the parsed selector so that a quoted label name
/// (`{"__name__"!="x"}`) or a comment cannot hide it. A selector that does
/// not parse returns `None`; `selector_filter` refuses it.
fn name_matcher_op(selector: &str) -> Option<String> {
    use promql_parser::label::MatchOp;
    use promql_parser::parser::{self, Expr};
    // As `selector_filter` does, a nameless selector PromQL refuses is
    // parsed again with a name.
    let expr = parser::parse(selector)
        .or_else(|_| parser::parse(&format!("selector{selector}")))
        .ok()?;
    let Expr::VectorSelector(sel) = expr else {
        return None;
    };
    sel.matchers
        .matchers
        .iter()
        .chain(sel.matchers.or_matchers.iter().flatten())
        .find(|m| m.name == "__name__" && !matches!(m.op, MatchOp::Equal))
        .map(|m| match m.op {
            MatchOp::NotEqual => "!=".to_string(),
            MatchOp::Re(_) => "=~".to_string(),
            MatchOp::NotRe(_) => "!~".to_string(),
            MatchOp::Equal => unreachable!(),
        })
}

/// Apply selectors to the sealed staging copy, never to the input. Work one
/// segment at a time; occupancy is collected across the table before pruning
/// restatements in its occupants stream.
fn filter_series(
    dst: &mut dendro::archive::ArchiveMut,
    selectors: &[MetricSelector],
) -> Result<(), Box<dyn std::error::Error>> {
    use metriken_storage::occupants;
    for source in dst.read_sources()? {
        let extra = metriken_query::Labels::from(source.meta.labels.clone());
        for table in dst
            .all_streams(source.id)?
            .into_iter()
            .filter(|s| occupants::table_of(s).is_none())
        {
            let stream = occupants::stream_of(&table);
            let mut labels = BTreeMap::new();
            for segment in dst.read_segments(source.id, &stream)? {
                for (_, occupant) in occupants::decode_segment(&segment.bytes)? {
                    labels.entry(occupant.occupant).or_insert(occupant.labels);
                }
            }
            let mut used = BTreeSet::new();
            for segment in dst.read_segment_meta(source.id, &table)? {
                let (seq, meta) = segment;
                let bytes = dst
                    .read_segment_bytes(source.id, &table, seq)?
                    .ok_or("missing copied segment")?;
                let projected = select_segment(&bytes, selectors, &extra, &labels, &mut used)?;
                dst.transaction(|tx| {
                    tx.delete_segment(source.id, &table, seq)?;
                    if let Some(bytes) = &projected {
                        tx.insert_segment(source.id, &table, seq, &meta, bytes)?;
                    }
                    Ok(())
                })?;
            }
            for segment in dst.read_segments(source.id, &stream)? {
                let rows = occupants::decode_segment(&segment.bytes)?;
                let rows: Vec<_> = rows
                    .iter()
                    .filter(|(_, o)| used.contains(&o.occupant))
                    .map(|(t, o)| (*t, o))
                    .collect();
                let bytes = if rows.is_empty() {
                    None
                } else {
                    Some(occupants::encode_segment(&rows, segment_props())?)
                };
                dst.transaction(|tx| {
                    tx.delete_segment(source.id, &stream, segment.seq)?;
                    if let Some(bytes) = &bytes {
                        tx.insert_segment(source.id, &stream, segment.seq, &segment.meta, bytes)?;
                    }
                    Ok(())
                })?;
            }
        }
    }
    Ok(())
}

fn segment_props() -> parquet::file::properties::WriterProperties {
    metriken_storage::segment_props(metriken_storage::default_compression())
}

/// Project wide columns, or mask each long metric independently before
/// removing rows with no remaining values. This matters when two metrics in
/// one long table are selected with different label matchers.
fn select_segment(
    bytes: &[u8],
    selectors: &[MetricSelector],
    extra: &metriken_query::Labels,
    occupants: &BTreeMap<u64, BTreeMap<String, String>>,
    used: &mut BTreeSet<u64>,
) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error>> {
    use arrow::array::{Array, BooleanArray, UInt64Array};
    use arrow::datatypes::Schema;
    use arrow::record_batch::RecordBatch;
    use dendro::rewrite::ColumnFilter;
    use metriken_storage::long;
    use parquet::arrow::{arrow_reader::ParquetRecordBatchReaderBuilder, ArrowWriter};
    use parquet::file::metadata::KeyValue;
    use std::sync::Arc;

    let builder = ParquetRecordBatchReaderBuilder::try_new(bytes::Bytes::copy_from_slice(bytes))?;
    let schema = builder.schema().clone();
    let mut metadata: Vec<_> = builder
        .metadata()
        .file_metadata()
        .key_value_metadata()
        .into_iter()
        .flatten()
        .filter(|kv| kv.key != "ARROW:schema")
        .cloned()
        .collect();
    let is_long = metadata
        .iter()
        .any(|kv| kv.key == long::LAYOUT_KEY && kv.value.as_deref() == Some(long::LAYOUT_LONG));
    let empty = BTreeSet::new();
    let structural = metriken_storage::KeepMetrics::new(&empty);
    let data: Vec<_> = schema
        .fields()
        .iter()
        .enumerate()
        .filter(|(_, f)| structural.is_data(f))
        .map(|(i, _)| i)
        .collect();
    let matches = |i: usize, occupant: Option<u64>| {
        let field = schema.field(i);
        let mut labels = metriken_query::Labels::from_metadata(field.metadata());
        if let Some(id) = occupant {
            labels
                .inner
                .insert(long::OCCUPANT_LABEL.to_string(), id.to_string());
            if let Some(extra) = occupants.get(&id) {
                for (k, v) in extra {
                    labels.inner.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
        metriken_storage::labeled::add_labels(&mut labels, extra);
        // The selectors that match, so that a selector is marked as having
        // matched only once a kept row holds a value for it.
        selectors
            .iter()
            .enumerate()
            .filter(|(_, s)| s.matches(field, &labels))
            .map(|(k, _)| k)
            .collect::<Vec<usize>>()
    };
    // Match per physical column/occupant once, rather than once per sample.
    let decisions: BTreeMap<_, Vec<Vec<usize>>> = if is_long {
        occupants
            .keys()
            .map(|id| {
                (
                    Some(*id),
                    data.iter().map(|i| matches(*i, Some(*id))).collect(),
                )
            })
            .collect()
    } else {
        BTreeMap::from([(None, data.iter().map(|i| matches(*i, None)).collect())])
    };
    let kept_data: Vec<_> = data
        .iter()
        .enumerate()
        .filter(|(p, _)| decisions.values().any(|d| !d[*p].is_empty()))
        .map(|(p, i)| (*i, p))
        .collect();
    if kept_data.is_empty() {
        return Ok(None);
    }
    let indices: Vec<_> = schema
        .fields()
        .iter()
        .enumerate()
        .filter(|(i, f)| {
            if structural.is_data(f) {
                return kept_data.iter().any(|(j, _)| j == i);
            }
            if structural.keep(f) {
                return true;
            }
            let owner = f
                .name()
                .strip_suffix(":window_begin")
                .or_else(|| f.name().strip_suffix(":window_width"));
            owner.is_some_and(|owner| {
                kept_data.iter().any(|(j, _)| {
                    schema
                        .field(*j)
                        .name()
                        .strip_suffix(":buckets")
                        .unwrap_or(schema.field(*j).name())
                        == owner
                })
            })
        })
        .map(|(i, _)| i)
        .collect();
    let projected = schema.project(&indices)?;
    let projected = Arc::new(Schema::new_with_metadata(
        projected
            .fields()
            .iter()
            .map(|f| f.as_ref().clone().with_nullable(true))
            .collect::<Vec<_>>(),
        projected.metadata().clone(),
    ));
    let mut batches = Vec::new();
    let mut column_occupants: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
    let mut all_occupants = BTreeSet::new();
    for batch in builder.build()? {
        let batch = batch?;
        let ids = if is_long {
            Some(
                batch
                    .column_by_name(long::OCCUPANT_COLUMN)
                    .and_then(|c| c.as_any().downcast_ref::<UInt64Array>())
                    .ok_or("long segment has no UInt64 occupant")?,
            )
        } else {
            None
        };
        let mut columns = Vec::new();
        for i in &indices {
            let column = batch.column(*i);
            let owner = schema
                .field(*i)
                .name()
                .strip_suffix(":window_begin")
                .or_else(|| schema.field(*i).name().strip_suffix(":window_width"));
            let position = kept_data
                .iter()
                .find(|(j, _)| {
                    j == i
                        || owner.is_some_and(|o| {
                            schema
                                .field(*j)
                                .name()
                                .strip_suffix(":buckets")
                                .unwrap_or(schema.field(*j).name())
                                == o
                        })
                })
                .map(|(_, p)| *p);
            let column = if let (Some(ids), Some(position)) = (ids, position) {
                let drop = BooleanArray::from_iter((0..batch.num_rows()).map(|row| {
                    !decisions
                        .get(&Some(ids.value(row)))
                        .is_some_and(|d| !d[position].is_empty())
                }));
                arrow::compute::nullif(column.as_ref(), &drop)?
            } else {
                column.clone()
            };
            columns.push(column);
        }
        let out = RecordBatch::try_new(projected.clone(), columns)?;
        let retained = BooleanArray::from_iter((0..out.num_rows()).map(|row| {
            let mut has_value = false;
            for (i, p) in &kept_data {
                let name = schema.field(*i).name();
                if !out.column_by_name(name).unwrap().is_null(row) {
                    has_value = true;
                    if let Some(d) = decisions.get(&ids.map(|ids| ids.value(row))) {
                        for k in &d[*p] {
                            selectors[*k].matched.set(true);
                        }
                    }
                    if let Some(ids) = ids {
                        column_occupants
                            .entry(name.clone())
                            .or_default()
                            .insert(ids.value(row));
                        all_occupants.insert(ids.value(row));
                    }
                }
            }
            has_value
        }));
        let out = arrow::compute::filter_record_batch(&out, &retained)?;
        if out.num_rows() > 0 {
            batches.push(out);
        }
    }
    if batches.is_empty() {
        return Ok(None);
    }
    if is_long {
        used.extend(&all_occupants);
        metadata.retain(|kv| {
            kv.key != long::OCCUPANTS_KEY && !kv.key.starts_with(long::COLUMN_OCCUPANTS_PREFIX)
        });
        metadata.push(KeyValue::new(
            long::OCCUPANTS_KEY.to_string(),
            long::encode_occupant_ranges(all_occupants),
        ));
        for (i, _) in &kept_data {
            let name = schema.field(*i).name();
            metadata.push(KeyValue::new(
                long::column_occupants_key(name),
                long::encode_occupant_ranges(column_occupants.remove(name).unwrap_or_default()),
            ));
        }
    }
    let mut bytes = Vec::new();
    let mut writer = ArrowWriter::try_new(
        &mut bytes,
        projected,
        Some(
            segment_props()
                .into_builder()
                .set_key_value_metadata(Some(metadata))
                .build(),
        ),
    )?;
    for batch in batches {
        writer.write(&batch)?;
    }
    writer.close()?;
    Ok(Some(bytes))
}

/// Filter the dendro archive at `path` to what `keep` names, in place or
/// into `output` (a new `.dendro`). Any other file is refused, one an
/// earlier release wrote with the `upgrade` command spelled with `program`.
fn filter(
    path: &Path,
    keep: &Keep<'_>,
    output: Option<&Path>,
    program: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    match Container::of_path(path) {
        Container::Dendro => {
            if let Some(output) = output.filter(|o| o.extension().is_none_or(|e| e != "dendro")) {
                return Err(format!(
                    "{}: the output is a .dendro archive; give a name ending in .dendro",
                    output.display()
                )
                .into());
            }
            filter_dendro(path, keep, output).map(|_| ())
        }
        c => Err(::rez::container::not_dendro(&path.display().to_string(), c, program).into()),
    }
}

/// Copy the selected tables, sealing their live tails, then filter series in
/// the private copy. This keeps long rows and their occupant labels in sync.
/// Returns the selectors that matched no series in the tables kept, each of
/// which has been reported on stderr.
fn filter_dendro(
    path: &Path,
    keep: &Keep<'_>,
    output: Option<&Path>,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    use ::rez::occupants::table_of;
    use dendro::archive::Archive;
    use dendro::rewrite::CopySpec;
    use metriken_storage::table_sampler;

    // An `-o` naming another file must be a new `.dendro`; one naming the
    // input itself (`./live.dendro` for `live.dendro`) filters in place.
    let in_place = output.is_none_or(|o| super::legacy::same_path(o, path));
    if let Some(output) = output.filter(|_| !in_place) {
        super::legacy::check_new_dendro(output)?;
    }

    let selectors = keep
        .metrics
        .map(|inputs| {
            inputs
                .iter()
                .map(|s| MetricSelector::parse(s))
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let src = Archive::open(path)?;
    let tables: Vec<String> = crate::dendro_copy::streams(&src)?
        .into_iter()
        .filter(|s| table_of(s).is_none())
        .collect();
    let present: BTreeSet<String> = tables
        .iter()
        .map(|t| table_sampler(t).to_string())
        .collect();
    if let Some(names) = keep.tables {
        let unmatched: Vec<&str> = names
            .iter()
            .map(String::as_str)
            .filter(|n| !tables.iter().any(|t| table_is_under(t, n)))
            .collect();
        if !unmatched.is_empty() {
            return Err(format!(
                "no table named {} in {}; it holds: {}",
                unmatched.join(", "),
                path.display(),
                tables.join(", "),
            )
            .into());
        }
    }
    if let Some(names) = keep.samplers {
        let unmatched: Vec<&str> = names
            .iter()
            .map(String::as_str)
            .filter(|s| !present.contains(*s))
            .collect();
        if !unmatched.is_empty() {
            return Err(format!(
                "no sampler named {} in {}; it holds: {}",
                unmatched.join(", "),
                path.display(),
                present
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
            )
            .into());
        }
    }

    let dest = output.unwrap_or(path);
    let staging = super::legacy::staging_dir(dest)?;
    let staged = staging.path().join("filtered.dendro");

    let keep_stream =
        |stream: &str| -> bool { keep.keeps_table(table_of(stream).unwrap_or(stream)) };
    let spec = CopySpec {
        keep_streams: Some(&keep_stream),
        ..CopySpec::everything()
    };
    // The copy's own write handle, kept open: a reopen of `staged` can be
    // refused while a child process spawned meanwhile shares the copy's
    // writer lock (`dendro_copy::copy_open_with`).
    let (mut dst, _) = crate::dendro_copy::copy_open(&src, &staged, &spec)?;
    drop(src);
    let mut unmatched = Vec::new();
    if let Some(selectors) = &selectors {
        filter_series(&mut dst, selectors)?;
        for s in selectors.iter().filter(|s| !s.matched.get()) {
            eprintln!(
                "warning: --metrics {} matched no series in the tables kept",
                s.input
            );
            unmatched.push(s.input.clone());
        }
    }

    // An occupant stream whose table did not survive the projection names
    // occupants of nothing.
    let mut kept = 0usize;
    for source in dst.read_sources()? {
        let streams = dst.all_streams(source.id)?;
        let tables: BTreeSet<&str> = streams
            .iter()
            .map(String::as_str)
            .filter(|s| table_of(s).is_none())
            .collect();
        kept += tables.len();
        let orphan = |stream: &str| table_of(stream).is_some_and(|t| !tables.contains(t));
        if streams.iter().any(|s| orphan(s)) {
            dst.evict_streams_before(source.id, i64::MAX, &orphan)?;
        }
    }
    if kept == 0 {
        return Err(format!(
            "filtering {} kept no tables — refusing to overwrite it with an empty archive; \
             check the --metrics / {} names",
            path.display(),
            keep.flag,
        )
        .into());
    }
    // Rewritten segments no longer carry their original indexes. Index the
    // filtered copy through the write handle that made it.
    if keep.metrics.is_some() {
        metriken_storage::reindex::reindex_archive(&mut dst)?;
    }
    drop(dst);
    // In place, the filtered copy replaces the input, as asked; to a new
    // output, nothing that appeared there meanwhile is replaced.
    if in_place {
        std::fs::rename(&staged, path)?;
    } else {
        super::legacy::publish(&staged, dest)?;
    }
    println!(
        "Filtered {:?}: kept {} of {} tables",
        dest,
        kept,
        tables.len()
    );
    Ok(unmatched)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `--samplers` keeps a table by its name before the first `/`;
    /// `--tables` keeps a table by its whole name or a `/`-prefix of it, so
    /// it can select one group of a sampler. Given both, a table either
    /// keeps is kept.
    #[test]
    fn tables_select_by_name_or_prefix_and_samplers_by_sampler() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        let (cpu, cpu_usage) = (names(&["cpu"]), names(&["cpu/usage"]));
        fn by<'a>(
            samplers: Option<&'a BTreeSet<String>>,
            tables: Option<&'a BTreeSet<String>>,
        ) -> Keep<'a> {
            Keep {
                samplers,
                tables,
                metrics: None,
                flag: "--samplers",
            }
        }
        let all = by(None, None);
        assert!(all.keeps_table("cpu/usage") && all.keeps_table("mem"));

        let sampler = by(Some(&cpu), None);
        assert!(sampler.keeps_table("cpu") && sampler.keeps_table("cpu/usage"));
        assert!(!sampler.keeps_table("cpufreq") && !sampler.keeps_table("mem"));
        assert!(!by(Some(&cpu_usage), None).keeps_table("cpu/usage"));

        let table = by(None, Some(&cpu_usage));
        assert!(table.keeps_table("cpu/usage") && table.keeps_table("cpu/usage/x"));
        assert!(!table.keeps_table("cpu") && !table.keeps_table("cpu/usage2"));
        assert!(by(None, Some(&cpu)).keeps_table("cpu/usage"));

        let mem = names(&["mem"]);
        let both = by(Some(&mem), Some(&cpu_usage));
        assert!(both.keeps_table("mem/info") && both.keeps_table("cpu/usage"));
        assert!(!both.keeps_table("cpu/freq"));
    }

    /// A [`Keep`] of `samplers` and `metrics`, spelled as rezolus spells it.
    fn keep<'a>(
        samplers: Option<&'a BTreeSet<String>>,
        metrics: Option<&'a BTreeSet<String>>,
    ) -> Keep<'a> {
        Keep {
            samplers,
            tables: None,
            metrics,
            flag: "--samplers",
        }
    }

    /// A `.rez` is refused, naming the upgrade, and left as it was.
    #[test]
    fn a_legacy_recording_is_refused_with_the_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["v3.rez", "v2.rez"] {
            let path = ::rez::fixtures::committed_rez(name, dir.path());
            let before = std::fs::read(&path).unwrap();
            let out = dir.path().join(format!("{name}.dendro"));
            let err = filter(&path, &keep(Some(&set(&["a"])), None), Some(&out), "tool")
                .unwrap_err()
                .to_string();
            assert!(err.contains("tool recording upgrade"), "{name}: {err}");
            assert!(!out.exists(), "{name}");
            assert_eq!(std::fs::read(&path).unwrap(), before, "{name} unchanged");
        }
    }

    fn dendro_streams(path: &Path) -> Vec<String> {
        let db = dendro::archive::Archive::open(path).unwrap();
        let id = db.read_sources().unwrap()[0].id;
        let mut s = db.all_streams(id).unwrap();
        s.sort();
        s
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    /// A filter in place replaces the input with the filtered copy, also when
    /// `-o` names the input by another spelling; an `-o` naming another file
    /// that exists is refused before anything is written.
    #[test]
    fn filter_in_place_and_an_existing_output() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("rec.dendro");
        crate::dendro_copy::fixtures::recorded(&src, 10, true);
        let all = dendro_streams(&src);
        assert!(all.len() > 2, "{all:?}");
        let taken = dir.path().join("taken.dendro");
        std::fs::write(&taken, b"theirs").unwrap();
        let err = filter_dendro(&src, &keep(Some(&set(&["threads"])), None), Some(&taken))
            .unwrap_err()
            .to_string();
        assert!(err.contains("already exists"), "{err}");
        assert_eq!(std::fs::read(&taken).unwrap(), b"theirs");
        assert_eq!(dendro_streams(&src), all);

        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let respelled = dir.path().join("sub").join("..").join("rec.dendro");
        filter_dendro(
            &src,
            &keep(Some(&set(&["threads"])), None),
            Some(&respelled),
        )
        .unwrap();
        assert_eq!(
            dendro_streams(&src),
            vec![
                "threads/tasks".to_string(),
                "threads/tasks/occupants".to_string()
            ]
        );
    }

    /// An in-place filter writes a copy and renames it over the input; an
    /// archive with two sources under one uuid (written before
    /// 6.0.0-alpha.169) is copied with the second under a fresh uuid, its
    /// origin the first's.
    #[test]
    fn filter_in_place_keeps_two_sources_under_one_uuid() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.dendro"), dir.path().join("b.dendro"));
        crate::dendro_copy::fixtures::recorded(&a, 6, true);
        crate::dendro_copy::fixtures::recorded(&b, 6, true);
        let old = dir.path().join("old.dendro");
        crate::parquet_tools::combine::run_combine_for_test(&[a, b], &old).unwrap();
        ::rez::fixtures::one_uuid(&old);
        let uuid = dendro::archive::Archive::open(&old)
            .unwrap()
            .read_sources()
            .unwrap()[0]
            .uuid
            .clone()
            .unwrap();
        filter_dendro(&old, &keep(Some(&set(&["threads"])), None), None).unwrap();
        let rows = dendro::archive::Archive::open(&old)
            .unwrap()
            .read_sources()
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter().all(|r| r.identity() == Some(&*uuid)),
            "{rows:?}"
        );
    }

    /// `--samplers` keeps a long table's occupant stream with its table.
    #[test]
    fn filter_dendro_by_sampler_keeps_the_occupant_stream_with_its_table() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("rec.dendro");
        crate::dendro_copy::fixtures::recorded(&src, 10, true);
        let out = dir.path().join("threads.dendro");
        filter_dendro(&src, &keep(Some(&set(&["threads"])), None), Some(&out)).unwrap();
        assert_eq!(
            dendro_streams(&out),
            vec![
                "threads/tasks".to_string(),
                "threads/tasks/occupants".to_string()
            ]
        );
    }

    /// A child process forked while the copy's write handle is open shares
    /// its lock until it execs, so a reopen by path is refused. The test holds
    /// a duplicate of the lock to stand in for that child; the column
    /// projection re-indexes through the handle and is not.
    #[cfg(unix)]
    #[test]
    fn filter_dendro_by_metric_reindexes_through_its_handle_while_its_lock_is_shared() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("rec.dendro");
        crate::dendro_copy::fixtures::recorded(&src, 10, true);
        let out = dir.path().join("mem.dendro");
        let held = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let slot = held.clone();
        let dir_path = dir.path().to_path_buf();
        crate::dendro_copy::AFTER_COPY.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                *slot.borrow_mut() = crate::dendro_copy::share_locks_under(&dir_path);
            }))
        });
        filter_dendro(&src, &keep(None, Some(&set(&["mem_free"]))), Some(&out)).unwrap();
        assert!(!held.borrow().is_empty(), "the hook held the copy's lock");
    }

    /// `--metrics` trims columns and keeps a long table long; a table with no
    /// kept metric goes, and so does its occupant stream.
    #[test]
    fn filter_dendro_by_metric_keeps_long_tables_long() {
        use metriken_query::MetricsSource;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("rec.dendro");
        crate::dendro_copy::fixtures::recorded(&src, 10, true);

        let mem = dir.path().join("mem.dendro");
        filter_dendro(&src, &keep(None, Some(&set(&["mem_free"]))), Some(&mem)).unwrap();
        assert_eq!(dendro_streams(&mem), vec!["memory/meminfo".to_string()]);

        let tasks = dir.path().join("tasks.dendro");
        filter_dendro(&src, &keep(None, Some(&set(&["task_ops"]))), Some(&tasks)).unwrap();
        assert_eq!(
            dendro_streams(&tasks),
            vec![
                "threads/tasks".to_string(),
                "threads/tasks/occupants".to_string()
            ]
        );
        let open = |p: &Path| {
            ::rez::reader::RezReader::open_recordings(
                p,
                metriken_storage::BufferPool::new(64 * 1024 * 1024),
            )
            .unwrap()
            .remove(0)
            .1
        };
        let (a, b) = (open(&src), open(&tasks));
        let q = "sum by (comm) (rate(task_ops[3s]))";
        let (start, end) = a.time_range().unwrap();
        let answer = |r: &::rez::reader::RezReader| {
            let metriken_query::QueryResult::Matrix { result, .. } =
                r.query_range(q, start, end + 1.0, 1.0).unwrap()
            else {
                panic!("a matrix");
            };
            let mut out: Vec<(String, Vec<(f64, f64)>)> = result
                .into_iter()
                .map(|s| (s.metric.get("comm").cloned().unwrap_or_default(), s.values))
                .collect();
            out.sort_by(|x, y| x.0.cmp(&y.0));
            out
        };
        let (x, y) = (answer(&a), answer(&b));
        assert_eq!(x.len(), 2, "two threads, by their labels: {x:?}");
        assert_eq!(x, y, "the kept metric answers the same");

        // Each table segment of a projected copy is indexed as the writer
        // indexes it: a re-index finds nothing to replace.
        drop((a, b));
        for out in [&mem, &tasks] {
            let report = metriken_storage::reindex::reindex(out).unwrap();
            assert_eq!(report.replaced, 0, "{report:?}");
            assert!(report.current > 0, "{report:?}");
        }
    }

    fn labelled_fixture(path: &Path, long: bool, finish: ::rez::fixtures::Finish) {
        use ::rez::fixtures::{self, ANCHOR};
        let rows = (0..8)
            .map(|i| {
                let ts = ANCHOR + i * 1_000_000_000;
                let snap = if long {
                    crate::dendro_copy::fixtures::tick(i)
                } else {
                    let counters = [("api-1", "svc"), ("api-2", "svc"), ("worker", "batch")]
                        .into_iter()
                        .map(|(pod, namespace)| {
                            let mut c = fixtures::counter("restarts", "pods", i, None);
                            c.name = format!("restarts_{pod}");
                            c.metadata.extend(fixtures::map(&[
                                ("pod", pod),
                                ("namespace", namespace),
                                ("host", "exporter"),
                            ]));
                            c
                        })
                        .collect();
                    fixtures::snap(ts, counters, vec![])
                };
                (snap, ts)
            })
            .collect();
        fixtures::write_dendro(
            path,
            &[fixtures::Source {
                labels: fixtures::map(&[("host", "cluster"), ("source", "rezolus")]),
                metadata: BTreeMap::new(),
                rows,
            }],
            Some(3),
            finish,
        );
    }

    fn answer(path: &Path, query: &str) -> Vec<metriken_query::MatrixSample> {
        use metriken_query::MetricsSource;
        let (_, reader) = ::rez::reader::RezReader::open_recordings(
            path,
            metriken_storage::BufferPool::new(64 * 1024 * 1024),
        )
        .unwrap()
        .remove(0);
        let (start, end) = reader.time_range().unwrap();
        let query = if query == "mem_free" {
            query.to_string()
        } else {
            format!("rate({query}[3s])")
        };
        let metriken_query::QueryResult::Matrix { mut result, .. } =
            reader.query_range(&query, start, end + 1.0, 1.0).unwrap()
        else {
            panic!("expected matrix")
        };
        result.sort_by_key(|s| format!("{:?}", BTreeMap::from_iter(s.metric.clone())));
        result
    }

    #[test]
    fn selectors_keep_exactly_the_series_a_query_selects() {
        for finish in [
            ::rez::fixtures::Finish::Finalized,
            ::rez::fixtures::Finish::Live,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let src = dir.path().join("pods.dendro");
            labelled_fixture(&src, false, finish);
            for (n, (selector, count)) in [
                (r#"restarts{pod="api-1"}"#, 1),
                (r#"restarts{pod!="api-1"}"#, 2),
                (r#"restarts{pod=~"api-.*"}"#, 2),
                (r#"restarts{pod!~"api-.*"}"#, 1),
                (r#"restarts{namespace="svc",pod=~".*-2"}"#, 1),
                (r#"restarts{missing=""}"#, 3),
                (r#"restarts{missing!="present"}"#, 3),
                (r#"restarts{missing=~".*"}"#, 3),
                (r#"restarts{missing!~".+"}"#, 3),
                (r#"restarts{host="cluster",exported_host="exporter"}"#, 3),
                ("restarts", 3),
            ]
            .into_iter()
            .enumerate()
            {
                let out = dir.path().join(format!("{n}.dendro"));
                let expected = answer(&src, selector);
                assert_eq!(expected.len(), count, "{selector}");
                filter_dendro(&src, &keep(None, Some(&set(&[selector]))), Some(&out)).unwrap();
                let actual = answer(&out, "restarts");
                assert_eq!(actual.len(), expected.len(), "{selector}");
                for (a, b) in actual.iter().zip(&expected) {
                    assert_eq!(a.metric, b.metric, "{selector}");
                    assert_eq!(a.values, b.values, "{selector}");
                }
            }
        }
    }

    #[test]
    fn a_bare_physical_column_name_keeps_that_column() {
        // `restarts_api-1` is not valid PromQL; a bare name is matched as a
        // name or physical column name without being parsed.
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("pods.dendro");
        labelled_fixture(&src, false, ::rez::fixtures::Finish::Finalized);
        let out = dir.path().join("one.dendro");
        filter_dendro(
            &src,
            &keep(None, Some(&set(&["restarts_api-1"]))),
            Some(&out),
        )
        .unwrap();
        let kept = answer(&out, "restarts");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].metric.get("pod").map(String::as_str), Some("api-1"));
    }

    #[test]
    fn name_matchers_other_than_equal_are_refused() {
        // Refused, by `name_matcher_op` or, for a selector PromQL itself
        // refuses, by `selector_filter`.
        for selector in [
            r#"{__name__!="x"}"#,
            r#"{pod="a", __name__=~"x.*"}"#,
            r#"{__name__ !~ "x"}"#,
            r#"{"__name__"!="x", pod="a"}"#,
            "{pod=\"a\" # \"\n, __name__!=\"x\"}",
        ] {
            assert!(MetricSelector::parse(selector).is_err(), "{selector}");
        }
        assert_eq!(
            name_matcher_op(r#"{"__name__"!="x", pod="a"}"#).as_deref(),
            Some("!=")
        );
        for selector in [
            r#"{__name__="x"}"#,
            r#"x{pod="__name__!=y"}"#,
            r#"x{pod="a\"__name__!=", ns="b"}"#,
            r#"x{my__name__!="y"}"#,
        ] {
            assert_eq!(name_matcher_op(selector), None, "{selector}");
            assert!(MetricSelector::parse(selector).is_ok(), "{selector}");
        }
    }

    #[test]
    fn long_selectors_prune_rows_and_occupant_restatements() {
        use ::rez::occupants;
        use arrow::array::{Array, UInt64Array};
        for finish in [
            ::rez::fixtures::Finish::Finalized,
            ::rez::fixtures::Finish::Live,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let src = dir.path().join("threads.dendro");
            labelled_fixture(&src, true, finish);
            for (n, (selector, count)) in [
                (r#"task_ops{comm="nginx"}"#, 1),
                (r#"task_ops{comm!="nginx"}"#, 1),
                (r#"task_ops{comm=~"ng.*"}"#, 1),
                (r#"task_ops{comm!~"ng.*"}"#, 1),
                ("task_ops", 2),
            ]
            .into_iter()
            .enumerate()
            {
                let out = dir.path().join(format!("{n}.dendro"));
                filter_dendro(&src, &keep(None, Some(&set(&[selector]))), Some(&out)).unwrap();
                let expected = answer(&src, selector);
                let actual = answer(&out, "task_ops");
                assert_eq!(actual.len(), count, "{selector}");
                for (a, b) in actual.iter().zip(&expected) {
                    assert_eq!(a.metric, b.metric);
                    assert_eq!(a.values, b.values);
                }
                let archive = dendro::archive::Archive::open(&out).unwrap();
                let id = archive.read_sources().unwrap()[0].id;
                let mut ids = BTreeSet::new();
                for segment in archive
                    .read_segments(id, "threads/tasks/occupants")
                    .unwrap()
                {
                    for (_, o) in occupants::decode_segment(&segment.bytes).unwrap() {
                        if count == 1 {
                            assert_eq!(
                                o.labels["comm"],
                                if n == 0 || n == 2 { "nginx" } else { "redis" }
                            );
                        }
                        ids.insert(o.occupant);
                    }
                }
                assert_eq!(ids.len(), count);
                for segment in archive.read_segments(id, "threads/tasks").unwrap() {
                    for batch in
                        parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(
                            bytes::Bytes::from(segment.bytes),
                        )
                        .unwrap()
                        .build()
                        .unwrap()
                    {
                        let batch = batch.unwrap();
                        let col = batch
                            .column_by_name("occupant")
                            .unwrap()
                            .as_any()
                            .downcast_ref::<UInt64Array>()
                            .unwrap();
                        assert!((0..col.len()).all(|row| ids.contains(&col.value(row))));
                    }
                }
                drop(archive);
                let report = metriken_storage::reindex::reindex(&out).unwrap();
                assert_eq!(report.replaced, 0, "{report:?}");
            }
        }
    }

    #[test]
    fn a_long_table_with_no_matching_occupants_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("threads.dendro");
        labelled_fixture(&src, true, ::rez::fixtures::Finish::Live);
        let out = dir.path().join("memory.dendro");
        filter_dendro(
            &src,
            &keep(
                None,
                Some(&set(&[r#"task_ops{comm="absent"}"#, "mem_free"])),
            ),
            Some(&out),
        )
        .unwrap();
        assert_eq!(dendro_streams(&out), vec!["memory/meminfo"]);
        assert_eq!(
            answer(&out, "mem_free")[0].values,
            answer(&src, "mem_free")[0].values
        );
        let before = std::fs::read(&src).unwrap();
        let err = filter_dendro(
            &src,
            &keep(None, Some(&set(&[r#"task_ops{comm="absent"}"#]))),
            None,
        )
        .unwrap_err();
        assert!(err.to_string().contains("kept no tables"));
        assert_eq!(std::fs::read(&src).unwrap(), before);
    }

    #[test]
    fn long_metrics_in_one_table_can_keep_different_occupants() {
        use ::rez::fixtures::{self, ANCHOR};
        use metriken_exposition::Snapshot;
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("mixed.dendro");
        let rows = (0..8)
            .map(|i| {
                let Snapshot::V3(mut snap) = crate::dendro_copy::fixtures::tick(i) else {
                    unreachable!()
                };
                let Snapshot::V3(template) = crate::dendro_copy::fixtures::tick(0) else {
                    unreachable!()
                };
                let group = &mut snap.groups[0];
                group.schema = template.groups[0].schema.clone();
                let schema = Arc::make_mut(group.schema.as_mut().unwrap());
                let extra: Vec<_> = schema
                    .counters
                    .iter()
                    .cloned()
                    .map(|mut desc| {
                        desc.name = format!("other_{}", desc.name);
                        desc.metadata.insert("metric".into(), "other_ops".into());
                        desc
                    })
                    .collect();
                schema.counters.extend(extra);
                let mut worker = schema.counters[2].clone();
                worker.name = "other_worker".into();
                worker.metadata.extend(fixtures::map(&[
                    ("id", "2"),
                    ("comm", "worker"),
                    ("__uid__", "u-worker"),
                ]));
                schema.counters.push(worker);
                group.schema_hash = schema.hash();
                group.counters = vec![
                    Some(i * 10),
                    Some(i * 20),
                    Some(i * 30),
                    Some(i * 40),
                    Some(i * 50),
                ];
                (Snapshot::V3(snap), ANCHOR + i * 1_000_000_000)
            })
            .collect();
        fixtures::write_dendro(
            &src,
            &[fixtures::Source::rezolus(rows)],
            Some(3),
            fixtures::Finish::Live,
        );
        let out = dir.path().join("filtered.dendro");
        let selectors = [r#"task_ops{comm="nginx"}"#, r#"other_ops{comm="redis"}"#];
        let unmatched =
            filter_dendro(&src, &keep(None, Some(&set(&selectors))), Some(&out)).unwrap();
        assert!(unmatched.is_empty(), "{unmatched:?}");
        // The worker occupant holds other_ops values only, so a task_ops
        // selector naming it matches no series.
        let worker = r#"task_ops{comm="worker"}"#;
        let unmatched = filter_dendro(
            &src,
            &keep(None, Some(&set(&[worker, selectors[1]]))),
            Some(&dir.path().join("worker.dendro")),
        )
        .unwrap();
        assert_eq!(unmatched, [worker]);
        for (metric, selector) in ["task_ops", "other_ops"].into_iter().zip(selectors) {
            let (actual, expected) = (answer(&out, metric), answer(&src, selector));
            assert_eq!(expected.len(), 1, "fixture: {selector}");
            assert_eq!(actual.len(), 1, "filtered: {selector}");
            assert_eq!(actual[0].metric, expected[0].metric);
            assert_eq!(actual[0].values, expected[0].values);
        }
        // The worker has only other_ops. A bare task_ops keeps both of its
        // series, and drops that unrelated occupant and its all-null rows.
        let bare = dir.path().join("bare.dendro");
        filter_dendro(&src, &keep(None, Some(&set(&["task_ops"]))), Some(&bare)).unwrap();
        assert_eq!(answer(&bare, "task_ops").len(), 2);
        let archive = dendro::archive::Archive::open(&bare).unwrap();
        let id = archive.read_sources().unwrap()[0].id;
        let labels: BTreeSet<_> = archive
            .read_segments(id, "threads/tasks/occupants")
            .unwrap()
            .into_iter()
            .flat_map(|segment| ::rez::occupants::decode_segment(&segment.bytes).unwrap())
            .map(|(_, o)| o.labels["comm"].clone())
            .collect();
        assert_eq!(labels, set(&["nginx", "redis"]));
    }

    fn cli_args(values: &[&str]) -> super::super::cli::FilterArgs {
        use clap::FromArgMatches;
        let command = super::super::test_support::host().command();
        let matches = command.try_get_matches_from(values).unwrap();
        let args = super::super::cli::Recording::from_arg_matches(&matches).unwrap();
        let super::super::cli::Recording::Filter(args) = args else {
            panic!("filter")
        };
        args
    }

    #[test]
    fn metrics_file_and_repeated_flags_keep_the_same_union() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("pods.dendro");
        labelled_fixture(&src, false, ::rez::fixtures::Finish::Live);
        let file = dir.path().join("metrics.txt");
        std::fs::write(&file, "\n # KPI selectors\nrestarts{pod=\"api-1\", namespace=\"svc\"}\n\nrestarts{pod=\"worker\"}\n").unwrap();
        let selectors = [
            r#"restarts{pod="api-1", namespace="svc"}"#,
            r#"restarts{pod="worker"}"#,
        ];
        let flag = cli_args(&[
            "recording",
            "filter",
            src.to_str().unwrap(),
            "--metrics",
            selectors[0],
            "--metrics",
            selectors[1],
        ]);
        let from_file = cli_args(&[
            "recording",
            "filter",
            src.to_str().unwrap(),
            "--metrics-file",
            file.to_str().unwrap(),
        ]);
        assert_eq!(
            metric_inputs(&flag).unwrap(),
            metric_inputs(&from_file).unwrap()
        );
        for (n, mut args) in [flag, from_file].into_iter().enumerate() {
            args.output = Some(dir.path().join(format!("{n}.dendro")));
            run_inner(&super::super::test_support::host(), &args).unwrap();
        }
        let (a, b) = (
            answer(&dir.path().join("0.dendro"), "restarts"),
            answer(&dir.path().join("1.dendro"), "restarts"),
        );
        assert_eq!(a.len(), 2);
        for (a, b) in a.iter().zip(&b) {
            assert_eq!(a.metric, b.metric);
            assert_eq!(a.values, b.values);
        }
        let both = cli_args(&[
            "recording",
            "filter",
            src.to_str().unwrap(),
            "--metrics",
            "other,third",
            "--metrics-file",
            file.to_str().unwrap(),
        ]);
        assert_eq!(
            metric_inputs(&both).unwrap().unwrap(),
            set(&[selectors[0], selectors[1], "other", "third"])
        );
    }

    #[test]
    fn invalid_selectors_and_unreadable_lists_leave_input_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("pods.dendro");
        labelled_fixture(&src, false, ::rez::fixtures::Finish::Finalized);
        let before = std::fs::read(&src).unwrap();
        for bad in [
            r#"restarts{pod=~"["}"#,
            "sum(restarts{pod=\"api-1\"})",
            "restarts{pod=}",
            r#"{__name__!="restarts", pod="api-1"}"#,
            r#"{__name__=~"rest.*"}"#,
            r#"{__name__ !~ "x"}"#,
            r#"{"__name__"!="restarts", pod="api-1"}"#,
        ] {
            let args = cli_args(&[
                "recording",
                "filter",
                src.to_str().unwrap(),
                "--metrics",
                bad,
            ]);
            assert!(run_inner(&super::super::test_support::host(), &args)
                .unwrap_err()
                .contains("invalid metric selector"));
        }
        let file = dir.path().join("metrics.txt");
        let args = cli_args(&[
            "recording",
            "filter",
            src.to_str().unwrap(),
            "--metrics-file",
            file.to_str().unwrap(),
        ]);
        assert!(run_inner(&super::super::test_support::host(), &args)
            .unwrap_err()
            .contains("--metrics-file"));
        std::fs::write(&file, "# comment\nrestarts{pod=}\n").unwrap();
        assert!(run_inner(&super::super::test_support::host(), &args)
            .unwrap_err()
            .contains("metrics.txt:2:"));
        assert_eq!(std::fs::read(&src).unwrap(), before);
    }

    /// The `.rez` guards hold for a dendro archive: an unknown sampler is
    /// refused, and so is a filter that would keep nothing; the input is
    /// untouched either way.
    #[test]
    fn filter_dendro_refuses_an_unknown_sampler_and_an_empty_result() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("rec.dendro");
        crate::dendro_copy::fixtures::recorded(&src, 4, true);
        let before = std::fs::read(&src).unwrap();
        let err = filter_dendro(&src, &keep(Some(&set(&["nope"])), None), None).unwrap_err();
        assert!(err.to_string().contains("no sampler named nope"), "{err}");
        let err = filter_dendro(&src, &keep(None, Some(&set(&["absent"]))), None).unwrap_err();
        assert!(err.to_string().contains("kept no tables"), "{err}");
        assert_eq!(std::fs::read(&src).unwrap(), before);
    }
}
