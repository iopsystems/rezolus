// Shared viewer components and helpers used by both the server-backed
// viewer (script.js) and the static site viewer (site script.js).

import { ChartView } from './ui/chart_view.js';
import { expandLink, selectButton, compareToggle } from './ui/chart_controls.js';
import { isHistogramPlot, buildHistogramHeatmapSpec, resolvedStyle } from './charts/metric_types.js';
import { renderCompareChart } from './compare/compare.js';
import { captureContext } from './events/capture_events.js';
import {
    queryRangeForCapture, queryRangeDisplayForCapture, buildEffectiveQueries,
    promqlResultToHeatmapTriples, promqlResultToLinePair, promqlResultToSeriesMap,
    getStepOverride, CAPTURE_BASELINE, CAPTURE_EXPERIMENT,
    fetchQuantileSpectrumForPlot, nativeInterval, stepAtLeast,
    listCaptures, captureMetadata, mapLimit,
    fetchEntityHeatmapForCapture, isEntityQuery,
    withoutInfinities, boxplotWithoutInfinities, plotOwnOpts,
} from './data.js';
import { canonicalQuantileLabel, composeScatterLabel } from './compare/compare_math.js';
import { quantilesForKind } from './charts/util/spectrum_quantiles.js';
import { heatmapTriplesMinMax } from './charts/util/heatmap_data.js';
import { pairedSeriesNamer } from './charts/util/labels.js';
import { baseRoute, groupCompares, pinCompareMeta } from './features/group_utils.js';

// Normalization helpers for compare-mode captures.

// Convert the baseline plot spec's already-populated data into a
// capture-shaped object keyed by `id: 'baseline'`. The shape depends on
// chart style so the compare strategies can consume it uniformly.
const extractBaselineCapture = (spec, options = {}) => {
    const style = resolvedStyle(spec);
    const cap = { id: CAPTURE_BASELINE };

    if (style === 'line') {
        const data = spec.data;
        if (Array.isArray(data) && data.length >= 2) {
            cap.timeData = data[0] || [];
            cap.valueData = data[1] || [];
            // rate()/histogram value band (parallel to valueData), populated by
            // applyResultToPlot's single-series path; null for non-rate queries.
            cap.intervals = spec.intervals || null;
            // Parallel to valueData like intervals; drives the dashed overlay
            // for this capture.
            cap.interpolated = spec.interpolated || null;
        } else {
            cap.timeData = [];
            cap.valueData = [];
        }
        // Decimated boxplot columns (single series) for the compare envelope.
        cap.boxplot = Array.isArray(spec.boxplot) ? (spec.boxplot[0] || null) : null;
        return cap;
    }

    if (style === 'multi' || style === 'scatter') {
        const data = spec.data;
        const names = spec.series_names || [];
        const metrics = spec.series_metrics || [];
        const map = new Map();
        if (Array.isArray(data) && data.length >= 2) {
            const timeData = data[0] || [];
            for (let i = 1; i < data.length; i++) {
                let label = names[i - 1];
                if (style === 'scatter') {
                    // Use the multi-dim-aware composer when the raw
                    // metric is available (applyResultToPlot now stashes
                    // it on spec.series_metrics). Falls back to the
                    // legacy single-string path for any caller that
                    // populates spec.data without going through the
                    // standard pipeline.
                    const metric = metrics[i - 1];
                    const composed = metric ? composeScatterLabel(metric, options) : null;
                    if (composed) label = composed;
                    else {
                        const canonical = canonicalQuantileLabel(label);
                        if (canonical) label = canonical;
                    }
                }
                if (label == null) continue;
                // A percentile chart keeps +Inf for its out-of-bounds band
                // (markOverflow); a compare overlay draws it as a gap.
                map.set(String(label), { timeData, valueData: withoutInfinities(data[i] || []) });
            }
        }
        cap.seriesMap = map;
        return cap;
    }

    if (style === 'heatmap' || style === 'histogram_heatmap') {
        cap.timeData = spec.time_data || [];
        cap.heatmapData = spec.data || [];
        cap.bucketBounds = spec.bucket_bounds;
        const scanned = heatmapTriplesMinMax(cap.heatmapData);
        cap.minValue = scanned.min != null ? scanned.min : spec.min_value;
        cap.maxValue = scanned.max != null ? scanned.max : spec.max_value;
        return cap;
    }

    return cap;
};

// Convert an experiment PromQL range result (same JSON shape as the
// baseline got through applyResultToPlot) into the same capture shape
// produced by extractBaselineCapture.
const extractExperimentCapture = (spec, promqlResult, options = {}) => {
    const style = resolvedStyle(spec);
    const cap = { id: CAPTURE_EXPERIMENT };
    const results = promqlResult?.data?.result;
    if (!Array.isArray(results) || results.length === 0) {
        if (style === 'multi' || style === 'scatter') cap.seriesMap = new Map();
        else if (style === 'heatmap' || style === 'histogram_heatmap') {
            cap.timeData = []; cap.heatmapData = [];
        } else {
            cap.timeData = []; cap.valueData = [];
        }
        return cap;
    }

    if (style === 'line') {
        const pair = promqlResultToLinePair(results);
        cap.timeData = pair.timeData;
        cap.valueData = pair.valueData;
        cap.intervals = pair.intervals || null;
        cap.interpolated = pair.interpolated || null;
        // Decimated boxplot columns (fetched separately via display mode) for
        // the compare envelope — null when the fetch failed or is pending.
        // ±Infinity is a gap, as on the matrix path (parseFinite).
        cap.boxplot = Array.isArray(options.boxplot)
            ? boxplotWithoutInfinities(options.boxplot[0] || null)
            : null;
        return cap;
    }

    if (style === 'multi') {
        // Named to pair with the baseline's series (applyResultToPlot's
        // names), even when the experiment has one series.
        const nameOf = pairedSeriesNamer(
            spec.series_metrics || [], results.map((item) => item.metric || {}));
        cap.seriesMap = promqlResultToSeriesMap(results, (item) => nameOf(item.metric || {}));
        return cap;
    }

    if (style === 'scatter') {
        // Label rule (shared with the raw-matrix path below): multi-dim-aware
        // so percentile metrics with extra dims (per-cgroup, per-host) match
        // the baseline path key-for-key. `options.excludeValues` (the category
        // bridge) drops capture-identity dims (e.g. source=vllm vs source=sglang
        // in inference-library) so cross-capture matching still works. Falls
        // back to legacy canonicalQuantileLabel for malformed metrics with no
        // usable dims so we don't drop series silently.
        const scatterLabel = (item) =>
            composeScatterLabel(item.metric, options) || canonicalQuantileLabel(item);

        // Prefer the decimated display series (fetched on the baseline's grid),
        // so the experiment's percentile points share x-coordinates with the
        // baseline's decimated points. Without this the experiment falls back to
        // the raw per-second matrix while the baseline is on the ~budget grid,
        // and the two never line up (the axis tooltip then shows only one).
        const disp = Array.isArray(options.boxplot) ? options.boxplot : null;
        if (disp && disp.length > 0) {
            const map = new Map();
            for (const s of disp) {
                const label = scatterLabel(s);
                if (label == null) continue;
                map.set(String(label), {
                    timeData: Array.from(s.t),
                    valueData: withoutInfinities(Array.from(s.median)),
                });
            }
            cap.seriesMap = map;
            return cap;
        }

        cap.seriesMap = promqlResultToSeriesMap(results, scatterLabel);
        return cap;
    }

    if (style === 'heatmap') {
        const { timestamps, triples, minValue, maxValue } = promqlResultToHeatmapTriples(results);
        cap.timeData = timestamps.map(Number);
        cap.heatmapData = triples;
        cap.minValue = minValue;
        cap.maxValue = maxValue;
        return cap;
    }

    // histogram_heatmap — handled via a separate endpoint in the real
    // app; for compare mode we best-effort pass the raw PromQL result,
    // understanding the side-by-side strategy may degrade to no-data if
    // the shape doesn't match. Full support is follow-up work.
    cap.timeData = [];
    cap.heatmapData = [];
    return cap;
};

/**
 * Mithril component that fetches experiment data asynchronously and
 * then delegates rendering to the compare adapter. Renders a loading
 * placeholder until the experiment fetch resolves; an error
 * placeholder on fetch failure. When the fetch succeeds but the
 * strategy returns `false` (unsupported / not enough data), falls
 * back to rendering baseline-only.
 */
// Effective experiment-query step: explicit user override (granularity
// selector) > caller-supplied step prop > range-derived auto-step.
const effectiveExperimentStep = (attrs, range) => {
    const override = getStepOverride();
    if (override && override > 0) return override;
    if (attrs.step && attrs.step > 0) return attrs.step;
    return range.step;
};

// A capture's sampling interval in seconds: the range's when it carries
// one, else the capture's metadata's; null when neither does, which leaves
// the baseline's.
const captureInterval = async (captureId, range) => {
    const ok = (v) => (Number.isFinite(v) && v > 0 ? v : null);
    if (ok(range?.interval)) return range.interval;
    try {
        const meta = await captureMetadata(captureId);
        return ok((meta?.data ?? meta)?.interval);
    } catch (_) {
        return null;
    }
};

// The query a compare chart runs on a capture other than the baseline: the
// plot's query (a category template's per-side one when it has one) with the
// baseline's transforms, and the section's cgroup selection resolved as the
// baseline's is (`buildEffectiveQueries`), whether or not the cgroup selector
// has written the selection into the plot. Null when the plot needs a cgroup
// selection and none is active. `intervalSec` and `stepOverride` are
// buildEffectiveQuery's.
export const experimentQuery = (spec, {
    sectionRoute = null, activeCgroupPattern = null, intervalSec = null, stepOverride,
} = {}) => {
    const promql = spec.promql_query_experiment || spec.promql_query;
    if (!promql) return null;
    const queries = buildEffectiveQueries(
        { ...spec, promql_query: promql },
        { sectionRoute, crossCapture: true, activeCgroupPattern, intervalSec, stepOverride },
    );
    return queries?.[0]?.query ?? null;
};

// What a compare chart's experiment fetch is for: its query with no step
// override, so the key does not depend on the step (the view checks the step
// on its own) or on the baseline's metadata, which a refresh of a followed
// archive clears while it fetches it again.
const experimentQueryKey = ({ spec, sectionRoute = null, activeCgroupPattern = null }) =>
    experimentQuery(spec, { sectionRoute, activeCgroupPattern, stepOverride: null });

// Why an individual cgroup chart has no experiment query: nothing is selected.
const NO_CGROUPS_SELECTED = 'no cgroups selected';

// Fetch the experiment-side PromQL result and stash it on vnode.state.
// Records `_lastFetchedStep` so the component's view can detect when
// the granularity selector has moved and trigger another fetch.
const fetchExperimentResult = (vnode) => {
    const { spec, sectionRoute, activeCgroupPattern = null } = vnode.attrs;
    if (!spec.promql_query) {
        vnode.state.error = 'no PromQL query';
        return;
    }
    // The query this fetch is for, so the view can fetch again when it
    // changes (a cgroup selection changes it without remounting the chart).
    vnode.state._fetchedQuery = experimentQueryKey(vnode.attrs);
    if (vnode.state._fetchedQuery == null) {
        vnode.state.error = NO_CGROUPS_SELECTED;
        return;
    }
    // The range this fetch is for, so the view can fetch again when the
    // experiment's range is replaced (a followed archive grew).
    vnode.state._fetchedRange = vnode.attrs.experimentQueryRange;
    vnode.state._fetchInFlight = true;
    (async () => {
        try {
            // Range cached at compare-mode entry; fall back to a one-off
            // metadata fetch if absent (legacy entry paths).
            let range = vnode.attrs.experimentQueryRange;
            if (!range) {
                try {
                    const meta = await captureMetadata(CAPTURE_EXPERIMENT);
                    const data = meta?.data ?? meta;
                    const minT = data?.minTime ?? data?.min_time ?? data?.start_time;
                    const maxT = data?.maxTime ?? data?.max_time ?? data?.end_time;
                    if (minT != null && maxT != null) {
                        const start = Number(minT);
                        const end = Number(maxT);
                        if (Number.isFinite(start) && Number.isFinite(end) && end > start) {
                            const interval = nativeInterval(data);
                            range = {
                                start, end,
                                step: stepAtLeast(interval, (end - start) / 500),
                                interval,
                            };
                        }
                    }
                } catch (_) { /* best effort */ }
            }
            if (!range) {
                vnode.state.error = 'experiment metadata missing time range';
                vnode.state._fetchInFlight = false;
                m.redraw();
                return;
            }
            const step = effectiveExperimentStep(vnode.attrs, range);
            // Built against the experiment's own cadence, below which a step
            // override is not a stride. A range without one (the static
            // site's script.js builds one) takes it from the capture's
            // metadata.
            const intervalSec = await captureInterval(CAPTURE_EXPERIMENT, range);
            const query = experimentQuery(spec, { sectionRoute, activeCgroupPattern, intervalSec });
            // A per-entity heatmap is fetched as the baseline's was, at the
            // baseline's column spacing, so the two pair column for column.
            const res = entityHeatmap(spec, query)
                ? await fetchEntityHeatmapForCapture(
                    CAPTURE_EXPERIMENT, query, range, range.start, range.end, columnStep(spec),
                )
                : await queryRangeForCapture(
                    CAPTURE_EXPERIMENT, query, range.start, range.end, step,
                );
            vnode.state.experimentResult = res;
            vnode.state._lastFetchedStep = step;
            // Line charts also fetch the experiment's decimated boxplot so
            // compare mode can draw its min/max envelope (the matrix above has
            // no min/max). Best-effort — null leaves a plain median line. Match
            // the baseline's point count so both envelopes have similar density.
            vnode.state.experimentBoxplot = null;
            // Line AND scatter (percentile) charts fetch the experiment through
            // the SAME display decimation the baseline used, so both captures
            // land on identical x-grids. The baseline decimates from its NATIVE
            // step (max(1, interval)) down to the budget grid; the coarse
            // ~500-point query `step` above would instead leave the experiment
            // on a different, sparser grid (native < budget ⇒ no decimation),
            // so the overlaid series only coincide every few samples and the
            // axis tooltip flickers between showing one series or both. Match
            // the native step + baseline's point budget here so the experiment
            // decimates onto identical buckets. Line uses the single reduced
            // series (min/max envelope); scatter uses every per-quantile series
            // (see extractExperimentCapture).
            const displayStyle = resolvedStyle(spec);
            if (displayStyle === 'line' || displayStyle === 'scatter') {
                const pts = (Array.isArray(spec.boxplot) && spec.boxplot[0]?.t?.length)
                    ? spec.boxplot[0].t.length : 500;
                const nativeStep = nativeInterval(range);
                try {
                    vnode.state.experimentBoxplot = await queryRangeDisplayForCapture(
                        CAPTURE_EXPERIMENT, query, range.start, range.end, nativeStep, pts,
                    );
                } catch (_) { /* leave null → raw-matrix fallback */ }
            }
            // Invalidate the memoized capture so view() re-extracts
            // against the freshly fetched result.
            vnode.state._capExpResult = null;
        } catch (e) {
            // Some rejection paths throw primitives (null for bare
            // aborts, undefined for empty responses). String(e) would
            // surface "null"/"undefined" to the user; prefer a readable
            // message and log the raw value.
            console.error('[compare] experiment query failed', e);
            vnode.state.error = e?.message
                || (typeof e === 'string' && e)
                || 'experiment query failed';
        } finally {
            vnode.state._fetchInFlight = false;
            m.redraw();
        }
    })();
};

// Returns null on metadata failure; callers then fall back to data.js's
// 3600 s-capped baseline range — fine outside the diff path.
const fetchBaselineRange = async () => {
    try {
        const meta = await captureMetadata(CAPTURE_BASELINE);
        const data = meta?.data ?? meta;
        const minT = data?.minTime ?? data?.min_time ?? data?.start_time;
        const maxT = data?.maxTime ?? data?.max_time ?? data?.end_time;
        if (minT == null || maxT == null) return null;
        const start = Number(minT);
        const end = Number(maxT);
        if (!Number.isFinite(start) || !Number.isFinite(end) || end <= start) {
            return null;
        }
        // `interval` rides along so the shared-step calculation below can
        // floor at the baseline's own cadence rather than at one second.
        return { start, end, interval: nativeInterval(data) };
    } catch (_) {
        return null;
    }
};

// Both captures fetch with a SHARED step so buildDeltaSpectrum can pair
// samples by index. Without it, baseline (3600 s cap) and experiment
// (full duration) land on incompatible grids whenever durations differ
// and the diff path silently falls back to the baseline scatter.
const kickOffSpectrumFetch = (vnode, spec, kind) => {
    const expRange = vnode.attrs.experimentQueryRange;
    const quantiles = quantilesForKind(kind);
    const plotForFetch = { promql_query: spec.promql_query, opts: spec.opts };
    // Snapshot _lastFetchedStep: if granularity changes mid-fetch we
    // discard this result to avoid writing stale data into the cache.
    const stepAtLaunch = vnode.state._lastFetchedStep;

    (async () => {
        try {
            const baseRangeBare = await fetchBaselineRange();
            let baseRange = null;
            let expRangeOut = expRange || null;
            if (baseRangeBare && expRange?.step) {
                // Coarsest step avoids oversampling either capture.
                const baseStep = stepAtLeast(
                    baseRangeBare.interval,
                    (baseRangeBare.end - baseRangeBare.start) / 500,
                );
                const sharedStep = Math.max(baseStep, expRange.step);
                baseRange = { ...baseRangeBare, step: sharedStep };
                expRangeOut = { ...expRange, step: sharedStep };
            }

            const [base, exp] = await Promise.all([
                fetchQuantileSpectrumForPlot(plotForFetch, quantiles, CAPTURE_BASELINE, baseRange),
                fetchQuantileSpectrumForPlot(plotForFetch, quantiles, CAPTURE_EXPERIMENT, expRangeOut),
            ]);

            if (vnode.state._spectrumCachedStep !== stepAtLaunch) return;
            if (vnode.state._spectrumPending === kind) {
                vnode.state._spectrumPending = null;
            }
            if (!base || !exp) {
                m.redraw();
                return;
            }
            vnode.state._spectrumByKind = vnode.state._spectrumByKind || {};
            vnode.state._spectrumByKind[kind] = { baseline: base, experiment: exp };
            m.redraw();
        } catch (err) {
            if (vnode.state._spectrumCachedStep !== stepAtLaunch) return;
            console.error('[compare] spectrum fetch failed', err);
            if (vnode.state._spectrumPending === kind) {
                vnode.state._spectrumPending = null;
            }
            vnode.state.error = err?.message || 'spectrum fetch failed';
            m.redraw();
        }
    })();
};

// Time range from a capture's /metadata payload, or null. Mirrors the inline
// range computation the experiment fetch uses; shared by the extra-capture
// fetch below.
const rangeFromMeta = (meta) => {
    const data = meta?.data ?? meta;
    const minT = data?.minTime ?? data?.min_time ?? data?.start_time;
    const maxT = data?.maxTime ?? data?.max_time ?? data?.end_time;
    if (minT == null || maxT == null) return null;
    const start = Number(minT);
    const end = Number(maxT);
    if (!Number.isFinite(start) || !Number.isFinite(end) || end <= start) return null;
    const interval = nativeInterval(data);
    return {
        start, end,
        step: stepAtLeast(interval, (end - start) / 500),
        interval,
    };
};

// Extra captures in flight per chart. Each capture is two requests (the
// range query and the display query, issued together once its range is
// known), so four captures keep about eight requests queued behind the
// browser's per-host connection limit without crowding out the baseline
// fetches every other chart on the page is waiting on.
const EXTRA_CAPTURE_CONCURRENCY = 4;
// Distinguishes a range query that threw (the capture is dropped, as the
// sequential loop did) from one that resolved to nothing.
// Whether `spec` is a per-entity heatmap of `query`, fetched as the
// baseline's was (see `fetchEntityHeatmap` in data.js).
const entityHeatmap = (spec, query) => resolvedStyle(spec) === 'heatmap' && isEntityQuery(query);

// The spacing of the baseline heatmap's columns, or null without two.
const columnStep = (spec) => {
    const t = spec.time_data;
    return Array.isArray(t) && t.length >= 2 && t[1] > t[0] ? t[1] - t[0] : null;
};

const FETCH_FAILED = Symbol('fetch failed');

// Fetch every capture BEYOND baseline+experiment, for an N-way overlay.
//
// Additive and deliberately separate from `fetchExperimentResult`: the
// baseline/experiment path (and with it every two-capture strategy — diff,
// side-by-side, spectrum) is left exactly as it was, and this only adds the
// extra arms an overlay draws. With a plain A/B `listCaptures()` returns just
// baseline+experiment, so `extraCaptures` stays empty and nothing changes.
//
// The capture list and each capture's metadata come from the per-view memo
// in data.js, so a section's charts share one answer instead of each asking
// the backend again; the per-capture queries run through a bounded pool.
// Measured on a 20-recording archive (`#/cpu`, server viewer): metadata
// requests per load 347 -> 23, wall clock unchanged (the range queries
// pace it); docs/journal/2026-09-28-baseline-from-many-recordings.md,
// "The fetch loop was not the cost".
//
// A granularity change re-fires this while a pool may still be running;
// the launch stamp lets the older run's result be discarded rather than
// land last and overwrite the newer step's captures.
const fetchExtraCaptures = (vnode) => {
    const { spec, sectionRoute, activeCgroupPattern = null } = vnode.attrs;
    if (!spec.promql_query) return;
    const launch = (vnode.state._extrasLaunch = (vnode.state._extrasLaunch || 0) + 1);
    (async () => {
        try {
            const caps = await listCaptures();
            const extras = (Array.isArray(caps) ? caps : []).filter(
                (c) => c.id !== CAPTURE_BASELINE && c.id !== CAPTURE_EXPERIMENT,
            );
            if (extras.length === 0) {
                if (vnode.state._extrasLaunch === launch) vnode.state.extraCaptures = [];
                return;
            }
            const query = experimentQuery(spec, { sectionRoute, activeCgroupPattern });
            if (query == null) {
                if (vnode.state._extrasLaunch === launch) vnode.state.extraCaptures = [];
                return;
            }
            const displayStyle = resolvedStyle(spec);
            const wantBoxplot = displayStyle === 'line' || displayStyle === 'scatter';
            const pts = (Array.isArray(spec.boxplot) && spec.boxplot[0]?.t?.length)
                ? spec.boxplot[0].t.length : 500;

            // One capture: its range (memoized), then the range query and
            // the display query together. Null when the capture has no
            // usable range or its range query failed; a failed display
            // query leaves `boxplot` null for the raw-matrix fallback.
            const fetchOne = async (cap) => {
                let range;
                try {
                    range = rangeFromMeta(await captureMetadata(cap.id));
                } catch (_) { range = null; }
                if (!range) return null;
                const step = effectiveExperimentStep(vnode.attrs, range);
                const capQuery = experimentQuery(spec, {
                    sectionRoute, activeCgroupPattern, intervalSec: await captureInterval(cap.id, range),
                });
                const [result, boxplot] = await Promise.all([
                    (entityHeatmap(spec, capQuery)
                        ? fetchEntityHeatmapForCapture(
                            cap.id, capQuery, range, range.start, range.end, columnStep(spec),
                        )
                        : queryRangeForCapture(cap.id, capQuery, range.start, range.end, step))
                        .catch(() => FETCH_FAILED),
                    wantBoxplot
                        ? queryRangeDisplayForCapture(
                            cap.id, capQuery, range.start, range.end, nativeInterval(range), pts,
                        ).catch(() => null)
                        : Promise.resolve(null),
                ]);
                if (result === FETCH_FAILED) return null;
                return { id: cap.id, alias: cap.alias, result, boxplot };
            };
            const out = (await mapLimit(extras, EXTRA_CAPTURE_CONCURRENCY, fetchOne))
                .filter(Boolean);
            if (vnode.state._extrasLaunch !== launch) return;
            vnode.state.extraCaptures = out;
            // Invalidate the memoized extra caps so view() re-extracts.
            vnode.state._capExtrasResult = null;
            m.redraw();
        } catch (e) {
            // An overlay's extra arms failing must not break the A/B view.
            console.error('[compare] extra captures failed', e);
        }
    })();
};

// One query function per capture of a comparison, the baseline's first: the
// baseline's is `baselineQuery`, and each other capture's runs a query over
// that capture's own range. `baselineQuery` applies only the section's scope;
// anything else a query needs, such as the selected node, the caller puts in
// the query string. A capture whose metadata cannot be read, or that has no
// usable range, gets no function.
export const captureQueries = async (baselineQuery, {
    listCaptures: list = listCaptures,
    captureMetadata: metadata = captureMetadata,
    queryRangeForCapture: queryCapture = queryRangeForCapture,
} = {}) => {
    const caps = await list().catch(() => []);
    const others = (Array.isArray(caps) ? caps : []).filter((c) => c.id !== CAPTURE_BASELINE);
    const ranges = await Promise.all(others.map(async (cap) => {
        try {
            return rangeFromMeta(await metadata(cap.id));
        } catch (_) {
            return null;
        }
    }));
    return [
        baselineQuery,
        ...others.flatMap((cap, i) => {
            const range = ranges[i];
            return range ? [(query) => queryCapture(cap.id, query, range.start, range.end, range.step)] : [];
        }),
    ];
};

export const CompareChartWrapper = {
    oninit(vnode) {
        vnode.state.experimentResult = null;
        vnode.state.error = null;
        // The step at which experimentResult was last fetched. View-side
        // checks this against the current effective step on every redraw
        // and re-fetches when they diverge (granularity selector change).
        vnode.state._lastFetchedStep = null;
        vnode.state._fetchInFlight = false;
        // N-way overlay: any captures beyond baseline+experiment. Empty for a
        // plain A/B, so the two-capture paths below are unaffected.
        vnode.state.extraCaptures = [];
        // Kick off the initial fetches.
        fetchExperimentResult(vnode);
        fetchExtraCaptures(vnode);
    },

    view(vnode) {
        // Fetch again when what was fetched no longer matches the view: the
        // experiment's query (a cgroup, node or GPU selection), the step (the
        // granularity selector), or the experiment's range (a followed
        // archive grew). oninit runs once per component, so without these
        // checks the first result would stay on screen.
        if (!vnode.state._fetchInFlight && vnode.state._fetchedQuery !== undefined
            && experimentQueryKey(vnode.attrs) !== vnode.state._fetchedQuery) {
            // The query changed under this component (a cgroup, node or GPU
            // selection): what was fetched, or the error it gave, belongs to
            // the old query.
            vnode.state.error = null;
            vnode.state.experimentResult = null;
            vnode.state.extraCaptures = [];
            vnode.state._capExtrasResult = null;
            vnode.state._spectrumByKind = {};
            vnode.state._spectrumPending = null;
            fetchExperimentResult(vnode);
            fetchExtraCaptures(vnode);
        } else if (!vnode.state.error && !vnode.state._fetchInFlight) {
            const want = effectiveExperimentStep(vnode.attrs, { step: 0 });
            if (want > 0 && vnode.state._lastFetchedStep != null
                && want !== vnode.state._lastFetchedStep) {
                fetchExperimentResult(vnode);
                fetchExtraCaptures(vnode);
            } else if (vnode.state._lastFetchedStep != null
                && vnode.attrs.experimentQueryRange !== vnode.state._fetchedRange) {
                // The experiment's range was replaced on a refresh of a
                // followed archive: fetch it again over the new range, and
                // drop spectra fetched over the old one.
                vnode.state._spectrumByKind = {};
                vnode.state._spectrumPending = null;
                fetchExperimentResult(vnode);
                fetchExtraCaptures(vnode);
            }
        }

        const { spec, chartsState, interval, anchors, family, toggles, setChartToggle, captureLabels, categoryMembers } = vnode.attrs;

        if (vnode.state.error === NO_CGROUPS_SELECTED) {
            return m('div.chart-loading', 'No cgroups selected');
        }
        if (vnode.state.error) {
            return m('div.chart-error', `compare error: ${vnode.state.error}`);
        }
        if (!vnode.state.experimentResult) {
            return m('div.chart-loading', 'Loading experiment\u2026');
        }

        // Category bridge — drop capture-identity dims from the
        // cross-capture match key so bridge KPIs match symmetrically.
        const captureExtractOpts = (categoryMembers && categoryMembers.length > 0)
            ? { excludeValues: new Set(categoryMembers) }
            : {};

        // Memoize both captures on vnode.state keyed by spec.data /
        // experimentResult identity. Each extractor walks the raw data
        // (heatmap extract does an O(rows×bins) normalize), and nothing
        // else mutates spec.data or experimentResult between redraws —
        // tooltip/hover/zoom just re-run view() with the same inputs.
        if (vnode.state._capData !== spec.data) {
            vnode.state._capData = spec.data;
            vnode.state._baselineCap = extractBaselineCapture(spec, captureExtractOpts);
        }
        if (vnode.state._capExpResult !== vnode.state.experimentResult) {
            vnode.state._capExpResult = vnode.state.experimentResult;
            vnode.state._experimentCap = extractExperimentCapture(spec, vnode.state.experimentResult, { ...captureExtractOpts, boxplot: vnode.state.experimentBoxplot });
        }
        const baselineCap = vnode.state._baselineCap;
        const experimentCap = vnode.state._experimentCap;

        // N-way overlay: extract the extra captures (memoized on the fetched
        // array's identity). `extractExperimentCapture` stamps id=experiment,
        // so restore each extra's own id/alias — the overlay colors and names
        // by them. Empty for a plain A/B.
        if (vnode.state._capExtrasResult !== vnode.state.extraCaptures) {
            vnode.state._capExtrasResult = vnode.state.extraCaptures;
            vnode.state._extraCaps = (vnode.state.extraCaptures || []).map((ex) => {
                const cap = extractExperimentCapture(spec, ex.result, {
                    ...captureExtractOpts,
                    boxplot: ex.boxplot,
                });
                cap.id = ex.id;
                cap.alias = ex.alias;
                return cap;
            });
        }
        const extraCaps = vnode.state._extraCaps || [];

        // Compare-mode spectrum fetch: when a percentile chart has a
        // Full or Tail toggle on, we need the full/tail spectrum data
        // for both captures. Fetched in parallel, cached on vnode.state
        // by kind, invalidated when granularity changes (mirrors the
        // existing experiment refetch path).
        const chartId = spec?.opts?.id;
        const chartToggles = chartId && toggles ? toggles[chartId] : null;
        const spectrumKind = chartToggles?.spectrumKind || null;

        // Invalidate the spectrum cache when granularity changes
        // (we already track _lastFetchedStep for the experiment fetch;
        // reuse the same trigger).
        if (vnode.state._spectrumCachedStep !== vnode.state._lastFetchedStep) {
            vnode.state._spectrumByKind = {};
            vnode.state._spectrumPending = null;
            vnode.state._spectrumCachedStep = vnode.state._lastFetchedStep;
        }

        if (spectrumKind && resolvedStyle(spec) === 'scatter') {
            const cached = vnode.state._spectrumByKind?.[spectrumKind];
            if (!cached && vnode.state._spectrumPending !== spectrumKind) {
                vnode.state._spectrumPending = spectrumKind;
                kickOffSpectrumFetch(vnode, spec, spectrumKind);
                return m('div.chart-loading', 'Loading spectrum\u2026');
            }
            if (!cached) {
                return m('div.chart-loading', 'Loading spectrum\u2026');
            }
            // Augment captures with spectrum fields for the strategies.
            baselineCap.spectrumTimeData = cached.baseline.time_data;
            baselineCap.spectrumData = cached.baseline.data;
            baselineCap.spectrumSeriesNames = cached.baseline.series_names;
            baselineCap.spectrumColorMinAnchor = cached.baseline.color_min_anchor;
            experimentCap.spectrumTimeData = cached.experiment.time_data;
            experimentCap.spectrumData = cached.experiment.data;
            experimentCap.spectrumSeriesNames = cached.experiment.series_names;
            experimentCap.spectrumColorMinAnchor = cached.experiment.color_min_anchor;
        } else {
            // Toggle off (or chart is non-scatter): scrub any spectrum
            // fields left on the memoized capture objects from a prior
            // toggled-on render. Otherwise downstream consumers would
            // see stale truthy fields after the user disables the
            // spectrum view.
            for (const cap of [baselineCap, experimentCap]) {
                if (!cap) continue;
                cap.spectrumTimeData = undefined;
                cap.spectrumData = undefined;
                cap.spectrumSeriesNames = undefined;
                cap.spectrumColorMinAnchor = undefined;
            }
        }

        const result = renderCompareChart({
            // The compare overlays draw +Inf as a gap, so they take the
            // plot's own format, without the range markOverflow added.
            // Compare axes are relative to each capture's start, so an
            // absolute `time_range` (data.js pinTimeRange) does not apply.
            spec: { ...spec, opts: plotOwnOpts(spec), time_range: undefined },
            captures: [baselineCap, experimentCap, ...extraCaps],
            anchors: anchors || { baseline: 0, experiment: 0 },
            // The family-baseline setting (null for a plain A/B): every
            // capture but the experiment forms the baseline, drawn as a band.
            family: family || null,
            // Per-capture events and recording starts, for anchors that name
            // an event kind. Filled by app.js when compare mode starts.
            captureContext,
            toggles: toggles || {},
            setChartToggle,
            chartsState,
            interval,
            Chart: ChartView,
            captureLabels,
        });

        switch (result && result.kind) {
            case 'spec':
                return m(ChartView, { spec: result.spec, chartsState, interval });
            case 'vnode':
                return result.vnode;
            case 'split': {
                const specs = result.specs;
                if (!specs || specs.length === 0) {
                    return m('div.chart-error', 'compare: no shared labels between captures');
                }
                return m('div.compare-split-subgroup',
                    specs.map((s) => m('div.chart-wrapper', [
                        s._splitLabel && m('div.compare-split-label', s._splitLabel),
                        m(ChartView, { spec: s, chartsState, interval }),
                    ])));
            }
            case 'fallback':
            default:
                return m(ChartView, { spec, chartsState, interval });
        }
    },
};

/**
 * Factory for the Group component.
 *
 * @param {Function} getState - Returns { chartsState, heatmapEnabled,
 *     heatmapLoading, heatmapDataCache, compareMode?, toggles?,
 *     setChartToggle?, anchors? } with current values.
 */
export function createGroupComponent(getState) {
    return {
        view({ attrs }) {
            const state = getState();
            const {
                chartsState, heatmapEnabled, heatmapLoading, heatmapDataCache,
                toggles, setChartToggle, anchors, family, experimentQueryRange,
                baselineAlias, experimentAlias, activeCgroupPattern = null,
            } = state;
            // A recording beside a comparison draws as one capture.
            const compareMode = groupCompares(state.compareMode, attrs);
            const captureLabels = {
                baseline: baselineAlias || 'baseline',
                experiment: experimentAlias || 'experiment',
            };
            const sectionRoute = attrs.sectionRoute;
            const sectionName = attrs.sectionName;
            const interval = attrs.interval;
            const sectionHeatmapData = heatmapDataCache.get(sectionRoute);
            const isHeatmapMode = heatmapEnabled && !heatmapLoading;

            const isOverview = baseRoute(sectionRoute) === '/overview';
            const titlePrefix = isOverview ? attrs.name : sectionName;
            const prefixTitle = (opts) => titlePrefix
                ? { ...opts, title: `${titlePrefix}: ${opts.title}` }
                : opts;

            // Per-chart description renders OUTSIDE the chart-wrapper as
            // a block above it (see renderChart), so it sits at body
            // font-size and isn't squeezed by the absolute-positioned
            // header overlay. The header keeps title + compare toggles only.
            const chartHeader = (_opts, spec) => m('div.chart-header', [
                m('div.chart-title-row', [
                    m('span.chart-title', _opts.title),
                    compareMode && spec && compareToggle(spec, {
                        compareMode, toggles, setChartToggle,
                    }),
                ]),
            ]);

            // Known errata for the metrics a plot reads (`errata` on the
            // plot, from the section's recording; crates/dashboard errata.rs).
            // In compare mode the section is the baseline's, so the notice
            // names it.
            const chartErrata = (spec) => Array.isArray(spec.errata) && spec.errata.length > 0
                && m('div.chart-errata', { role: 'note' }, spec.errata.map((e) =>
                    m('p.chart-erratum', [
                        m('strong', compareMode
                            ? `Known erratum in ${captureLabels.baseline} (${e.severity}): `
                            : `Known erratum (${e.severity}): `),
                        m('code', e.metric), ' ',
                        e.summary, ' ',
                        m('span.chart-erratum-condition',
                            `${e.condition.charAt(0).toUpperCase()}${e.condition.slice(1)}.`), ' ',
                        m('a', { href: e.reference, target: '_blank', rel: 'noopener noreferrer' }, 'Fix'),
                    ])));

            const noCollapse = attrs.noCollapse || attrs.metadata?.no_collapse;
            // sectionMetadata is the section payload (set by renderServiceSection);
            // attrs.metadata is per-group config — unrelated.
            const categoryMembers = Array.isArray(attrs.sectionMetadata?.category_members)
                ? attrs.sectionMetadata.category_members
                : null;

            // Compat shim: if the incoming JSON still uses the legacy
            // `plots` shape (an array directly on the group), promote it
            // to a single unnamed subgroup so rendering stays uniform.
            const subgroups = attrs.subgroups
                ? attrs.subgroups
                : [{ name: null, description: null, plots: attrs.plots || [] }];

            // Whether a plot has any series data to show. Used to suppress
            // the group title + subgroup headers when the whole cluster is
            // empty (e.g. a section querying metrics that don't exist on
            // the host, like GPU on a CPU-only box).
            // A plot whose query is still in flight (`pending`) counts, so
            // its card holds its place while the query runs.
            const plotHasData = (plot) => plot.pending === true
                || (Array.isArray(plot.data) && plot.data.some((series) =>
                    Array.isArray(series) && series.length > 0
                ));
            const subgroupHasData = (sg) => (sg.plots || []).some(plotHasData);
            const groupHasData = subgroups.some(subgroupHasData);

            if (!groupHasData) return null;

            // Build the chart-body vnode for a given (maybe-prefixed) spec.
            // Picks the compare wrapper when in compare mode AND the spec has
            // a promql_query (service-template charts without one fall through
            // to the single-capture path even in compare mode).
            const chartBody = (renderSpec, sourceSpec) => sourceSpec.pending
                ? m('div.chart-loading.chart-pending', 'Loading\u2026')
                : (compareMode && sourceSpec.promql_query)
                ? m(CompareChartWrapper, {
                    spec: renderSpec,
                    chartsState,
                    interval,
                    anchors,
                    family,
                    toggles,
                    setChartToggle,
                    sectionRoute,
                    // Pass the user-effective step. CompareChartWrapper
                    // also consults _stepOverride internally, but
                    // including it in attrs keeps the value visible in
                    // the vnode.attrs trail for any future debugging.
                    step: getStepOverride() || interval,
                    experimentQueryRange,
                    captureLabels,
                    categoryMembers,
                    // The cgroup selection, which the experiment's query
                    // resolves as the baseline's does.
                    activeCgroupPattern,
                })
                : m(ChartView, { spec: renderSpec, chartsState, interval });

            const renderChart = (spec) => {
                if (spec.pending === 'hidden') return null;
                const isHistogramChart = isHistogramPlot(spec);
                // In compare mode, every chart takes the full chart-grid
                // row. Single line overlays benefit from the wider x-axis
                // to distinguish blue/green traces; split multi/scatter
                // and side-by-side heatmaps need the room structurally.
                // Histogram charts (percentile scatter, bucket heatmap,
                // quantile heatmap) also go full-width — the x-axis
                // density and the heatmap legend bar both need the room.
                const isFull = spec.width === 'full' || compareMode || isHistogramChart;
                const cellClass = isFull ? 'div.chart-cell.full-width' : 'div.chart-cell';

                let renderSpec;
                if (isHistogramChart && isHeatmapMode && sectionHeatmapData?.has(spec.opts.id)) {
                    renderSpec = buildHistogramHeatmapSpec(spec, sectionHeatmapData.get(spec.opts.id), prefixTitle(spec.opts));
                } else {
                    renderSpec = { ...spec, opts: prefixTitle(spec.opts), noCollapse };
                }

                return m(cellClass, [
                    renderSpec.opts.description
                        && m('p.chart-description', renderSpec.opts.description),
                    chartErrata(spec),
                    m('div.chart-wrapper', [
                        chartHeader(renderSpec.opts, renderSpec),
                        chartBody(renderSpec, spec),
                        expandLink(spec, sectionRoute),
                        selectButton(spec, sectionRoute, sectionName, attrs.name, pinCompareMeta(
                            state.compareMode, compareMode, {
                                baselineAlias: captureLabels.baseline,
                                experimentAlias: captureLabels.experiment,
                                categoryMembers,
                            },
                        )),
                    ]),
                ]);
            };

            return m(
                'div.group',
                { id: attrs.id },
                [
                    m('h2', `${attrs.name}`),
                    subgroups.map((sg) => {
                        const hasData = subgroupHasData(sg);
                        return m('div.subgroup', [
                            hasData && sg.name && m('h3.subgroup-title', sg.name),
                            hasData && sg.description && m('p.subgroup-description', sg.description),
                            m('div.charts', (sg.plots || []).map(renderChart)),
                        ]);
                    }),
                ],
            );
        },
    };
}

/**
 * Extract interval/version/source from any cached section response.
 */
export function getCachedSectionMeta(sectionResponseCache, interval) {
    const anyCached = Object.values(sectionResponseCache)[0];
    return {
        interval: anyCached?.interval || interval,
        version: anyCached?.version,
        source: anyCached?.source,
        filename: anyCached?.filename,
        start_time: anyCached?.start_time,
        end_time: anyCached?.end_time,
    };
}

/**
 * Build a Mithril component for a client-only section (System Info,
 * Metadata, Selection, Report) that has no backend data of its own.
 */
export function buildClientOnlySectionView(Main, sectionResponseCache, getSections, activeSection, getCompareMode) {
    return {
        view() {
            const anyCached = Object.values(sectionResponseCache)[0];
            return m(Main, {
                activeSection,
                groups: [],
                sections: typeof getSections === 'function' ? getSections() : [],
                compareMode: typeof getCompareMode === 'function' ? getCompareMode() : false,
                source: anyCached?.source,
                version: anyCached?.version,
                filename: anyCached?.filename,
                interval: anyCached?.interval,
                filesize: anyCached?.filesize,
                start_time: anyCached?.start_time,
                end_time: anyCached?.end_time,
            });
        },
    };
}
