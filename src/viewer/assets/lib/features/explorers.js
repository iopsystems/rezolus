import { ChartsState } from '../charts/chart.js';
import { ChartView } from '../ui/chart_view.js';
import {
    executePromQLRangeQuery, fetchHeatmapForPlot, getSelectedNode, injectLabel, buildEffectiveQueries,
    currentMetadata, chartQueryParams, heatmapQueryParams, rangeQueryParams, fetchFidelity,
    queryBaseline, nativeInterval, baselineCatalog,
} from '../data.js';
import {
    ContributorPanel, ContributorRequests, matchPair,
} from './cgroup_contributors.js';
import {
    FidelityPanel, FidelityRequests, zoomedParams, ZOOM_SETTLE_MS,
} from './fidelity_panel.js';
import { runCgroupVariants } from './cgroup_selection.js';
import { isHistogramPlot, buildHistogramHeatmapSpec } from '../charts/metric_types.js';
import { collectGroupPlots } from './group_utils.js';
import { readViewState, writeViewState } from '../ui/url_state.js';
import { scopeText, parseScopeText } from './scope_text.js';
import { visibleLabels, varyingLabelKeys } from '../charts/util/labels.js';

const UNIT_OPTIONS = [
    { value: '', label: 'Auto (none)' },
    { value: 'count', label: 'Count' },
    { value: 'rate', label: 'Rate (/s)' },
    { value: 'time', label: 'Time (ns)' },
    { value: 'bytes', label: 'Bytes' },
    { value: 'datarate', label: 'Data Rate (B/s)' },
    { value: 'bitrate', label: 'Bit Rate (bps)' },
    { value: 'percentage', label: 'Percentage (0–1 → %)' },
    { value: 'frequency', label: 'Frequency (Hz)' },
    { value: 'power', label: 'Power (W)' },
];

/** Render a unit-type selector dropdown with label (inline). */
const unitSelector = (current, onchange) =>
    m('label.unit-select-label', [
        'Unit: ',
        m('select.unit-select', {
            value: current,
            onchange: (e) => onchange(e.target.value),
            title: 'Y-axis unit type',
        }, UNIT_OPTIONS.map(o =>
            m('option', { value: o.value }, o.label),
        )),
    ]);

/** Build a format object for the given unit override (or null if empty). */
const buildFormatOverride = (unit) => {
    if (!unit) return undefined;
    const fmt = { unit_system: unit, precision: 2 };
    if (unit === 'percentage') fmt.range = { min: 0, max: 1 };
    return fmt;
};

/**
 * The format a chart is drawn with when the unit selector reads `unitOverride`
 * (`''` for none). The chart's own unit system keeps its whole format.
 * Another system keeps `unit`, the unit the series is stored in, which the
 * charts apply within its own dimension and ignore in any other. With a
 * stored unit the override's `range` is dropped: the charts apply `range`
 * to the stored values, and `percentage`'s 0 to 1 would cut a series stored
 * in `percent` (0 to 100) at 1%.
 */
export const chartFormat = (format, unitOverride) => {
    if (format && unitOverride === (format.unit_system || '')) return format;
    const override = buildFormatOverride(unitOverride);
    if (!override) return format;
    if (!(format && format.unit)) return override;
    const { range, ...rest } = override;
    return { ...rest, unit: format.unit };
};

/**
 * Build a human-readable series label from a PromQL metric map: `id` first,
 * then the other labels in `keys` (the labels that differ between the
 * result's series), or every visible label when `keys` is empty.
 */
const buildSeriesLabel = (metric, fallbackIdx, keys = []) => {
    if (!metric) return 'Series ' + (fallbackIdx + 1);
    const shown = keys.length > 0 ? new Set(keys) : null;

    const labels = [];
    if (metric.id !== undefined && (!shown || shown.has('id'))) labels.push(`id=${metric.id}`);

    const other = visibleLabels(metric)
        .filter(([k]) => k !== 'id' && (!shown || shown.has(k)))
        .sort((a, b) => a[0].localeCompare(b[0]))
        .map(([k, v]) => `${k}=${v}`);
    labels.push(...other);

    return labels.length > 0 ? labels.join(', ') : 'Series ' + (fallbackIdx + 1);
};

/** Transform multi-series PromQL result into { allData, seriesNames } or null. */
const buildMultiSeriesData = (resultData) => {
    const keys = varyingLabelKeys(resultData.map((item) => item.metric || {}));
    const seriesNames = [];
    const allData = [];
    let timestamps = null;

    for (let i = 0; i < resultData.length; i++) {
        const item = resultData[i];
        if (!item.values || !Array.isArray(item.values)) continue;

        seriesNames.push(buildSeriesLabel(item.metric, i, keys));

        if (!timestamps) {
            timestamps = item.values.map(([ts]) => ts);
            allData.push(timestamps);
        }
        allData.push(item.values.map(([, val]) => parseFloat(val)));
    }

    return allData.length > 1 ? { allData, seriesNames } : null;
};

/** Transform single-series PromQL result into [timestamps, values] or null. */
const buildSingleSeriesData = (resultData) => {
    const timestamps = [];
    const values = [];

    for (const item of resultData) {
        if (item.values && Array.isArray(item.values)) {
            for (const [ts, val] of item.values) {
                timestamps.push(ts);
                values.push(parseFloat(val));
            }
        } else if (item.value && Array.isArray(item.value) && item.value.length === 2) {
            timestamps.push(item.value[0]);
            values.push(parseFloat(item.value[1]));
        }
    }

    return timestamps.length > 0 ? [timestamps, values] : null;
};

/** Render a Chart component for a query result. */
const renderQueryChart = (resultData, query, chartsState, format) => {
    if (!resultData || resultData.length === 0) return m('p', 'No data returned');

    const isMulti = resultData.length > 1;

    if (isMulti) {
        const multi = buildMultiSeriesData(resultData);
        if (!multi) return null;

        const key = `query-chart-multi-${query}`;
        return m('div.query-chart', { key }, [
            m(ChartView, {
                spec: {
                    opts: { id: key, title: 'Query Result', style: 'multi', format },
                    data: multi.allData,
                    series_names: multi.seriesNames,
                },
                chartsState,
            }),
        ]);
    }

    const data = buildSingleSeriesData(resultData);
    if (!data) return null;

    const key = `query-chart-line-${query}`;
    return m('div.query-chart', { key }, [
        m(ChartView, {
            spec: {
                opts: { id: key, title: 'Query Result', style: 'line', format },
                data,
            },
            chartsState,
        }),
    ]);
};

/** Render a clickable example query item. */
const exampleQuery = (state, query, description) =>
    m('li', [
        m('code', {
            onclick: () => { state.query = query; state.executeQuery(); },
        }, query),
        description && (' - ' + description),
    ]);

/** Render a labeled input field with an Apply button. */
const fieldRow = (label, value, oninput, onApply) =>
    m('div.single-chart-field', [
        m('label', label),
        m('div.field-input-row', [
            m('input.field-input', {
                type: 'text',
                value,
                oninput,
                onkeydown: (e) => { if (e.key === 'Enter') onApply(); },
            }),
            m('button.field-apply-btn', { onclick: onApply }, 'Apply'),
        ]),
    ]);

// Attrs: { liveMode: boolean, isRecording: () => boolean }
export const QueryExplorer = {
    oninit(vnode) {
        vnode.state.query = '';
        vnode.state.result = null;
        vnode.state.error = null;
        vnode.state.loading = false;
        vnode.state.unitOverride = '';
        vnode.state.queryHistory = JSON.parse(
            localStorage.getItem('promql_history') || '[]',
        );
        vnode.state.queryChartsState = new ChartsState();

        vnode.state.executeQuery = async () => {
            if (!vnode.state.query.trim()) return;

            vnode.state.loading = true;
            vnode.state.error = null;

            try {
                let q = vnode.state.query;
                const node = getSelectedNode();
                if (node) q = injectLabel(q, 'node', node);
                vnode.state.result = await executePromQLRangeQuery(q);
            } catch (error) {
                vnode.state.error = error.message || 'Query failed';
            }

            vnode.state.loading = false;

            if (
                !vnode.state.error &&
                vnode.state.result &&
                !vnode.state.queryHistory.includes(vnode.state.query)
            ) {
                vnode.state.queryHistory.unshift(vnode.state.query);
                vnode.state.queryHistory = vnode.state.queryHistory.slice(0, 20);
                localStorage.setItem(
                    'promql_history',
                    JSON.stringify(vnode.state.queryHistory),
                );
            }

            m.redraw();
        };
    },

    oncreate(vnode) {
        if (vnode.attrs.liveMode) {
            vnode.state.liveInterval = setInterval(() => {
                const isRecording = vnode.attrs.isRecording;
                if (isRecording && isRecording() && vnode.state.query && vnode.state.result && !vnode.state.loading) {
                    vnode.state.executeQuery();
                }
            }, 5000);
        }
    },

    onremove(vnode) {
        if (vnode.state.liveInterval) clearInterval(vnode.state.liveInterval);
        if (vnode.state.queryChartsState) vnode.state.queryChartsState.clear();
    },

    view(vnode) {
        const st = vnode.state;

        return m('div.query-explorer', [
            m('div.query-input-section', [
                m('h2', 'PromQL Query Explorer'),
                m('div.query-input-wrapper', [
                    m('textarea.query-input', {
                        placeholder: 'Enter a PromQL query (e.g., sum(irate(syscall[5m])) or irate(network_bytes{direction="transmit"}[5m]))',
                        value: st.query,
                        oninput: (e) => { st.query = e.target.value; },
                        onkeydown: (e) => {
                            if (e.key === 'Enter' && e.ctrlKey) st.executeQuery();
                        },
                    }),
                    m('div.query-controls', [
                        m('button.execute-btn', {
                            onclick: () => st.executeQuery(),
                            disabled: st.loading,
                        }, st.loading ? 'Running...' : 'Execute Query (Ctrl+Enter)'),
                        unitSelector(st.unitOverride, (v) => {
                            st.unitOverride = v;
                            st.queryChartsState.clear();
                        }),
                    ]),
                ]),

                st.queryHistory.length > 0 && m('div.query-history', [
                    m('h3', 'Recent Queries'),
                    m('select.history-select', {
                        onchange: (e) => { st.query = e.target.value; },
                    }, [
                        m('option', { value: '' }, '-- Select from history --'),
                        st.queryHistory.map((q) =>
                            m('option', { value: q }, q.length > 80 ? q.substring(0, 77) + '...' : q),
                        ),
                    ]),
                ]),
            ]),

            st.error && m('div.error-message', [m('strong', 'Error: '), st.error]),

            st.result && m('div.query-result', [
                m('h3', 'Result'),
                st.result.status === 'success'
                    ? m('div.result-data', [
                        renderQueryChart(
                            st.result.data && st.result.data.result,
                            st.query,
                            st.queryChartsState,
                            buildFormatOverride(st.unitOverride),
                        ),
                    ])
                    : m('div.error-message', 'Query failed: ' + (st.result.error || 'Unknown error')),
            ]),

            m('div.example-queries', [
                m('h3', 'Example Queries'),
                m('ul', [
                    exampleQuery(st, 'sum(irate(syscall[5m]))'),
                    exampleQuery(st, 'sum(irate(cpu_usage[5m])) / 1e9 / cpu_cores', 'Average CPU utilization (0-1)'),
                    exampleQuery(st, 'sum(irate(network_bytes{direction="transmit"}[5m])) * 8', 'Network transmit (bits/sec)'),
                    exampleQuery(st, 'sum(irate(cpu_instructions[5m])) / sum(irate(cpu_cycles[5m]))', 'IPC (Instructions per Cycle)'),
                    exampleQuery(st, 'sum by (id) (irate(cpu_usage[5m])) / 1e9', 'Per-CPU usage (cores)'),
                    exampleQuery(st, 'sum by (state) (irate(cpu_usage[5m])) / 1e9', 'CPU by state (user/system)'),
                    exampleQuery(st, 'sum by (direction) (irate(network_bytes[5m]))', 'Network by direction'),
                    exampleQuery(st, 'histogram_quantile(0.95, scheduler_runqueue_latency)', 'P95 scheduler latency'),
                    exampleQuery(st, 'sum by (op) (irate(syscall[5m]))', 'Syscalls by operation'),
                ]),
            ]),
        ]);
    },
};

// Expanded view for a single chart — opened in a new tab from the "Expand" link.
// Shows one chart at full width with an editable PromQL query input below it.
// SHOW SAMPLES runs the query in raw mode: a point at each sample's own
// timestamp instead of on the step grid, for reading a series' cadence and
// jitter. The link's `time=raw` opens the view that way.
// Attrs: { data, chartId, applyResultToPlot: (plot, result) => void,
//          sectionRoute, activeCgroupPattern, comparing }. sectionRoute and
// activeCgroupPattern give the chart's own query the section's cgroup,
// node, GPU and instance selections, as processDashboardData does;
// `comparing` is true while an experiment is attached.
// The Fidelity panel below the chart (fidelity_panel.js) is closed unless
// the link carries `fidelity=1`; open, it describes the query that drew the
// chart (the section's, the view's own, or the heatmap's), over the part of
// it the chart's zoom shows once the zoom has settled.
// The Top cgroups panel (cgroup_contributors.js) is there only for a chart
// of a host-wide counter with a per-cgroup counterpart that the recording
// has; it is closed unless the link carries `contributors=1`, and reads the same
// range in view. `instance`, the section's recording in a combined view,
// names the recording its values come from.
export const SingleChartView = {
    oninit(vnode) {
        vnode.state.singleChartsState = new ChartsState();
        // The chart's zoom, as ChartsState last reported it once it settled
        // (null: the whole chart), for the Fidelity panel.
        vnode.state.zoom = null;
        vnode.state.zoomTimer = null;
        const watchZoom = () => vnode.state.singleChartsState.subscribeZoom((zoom) => {
            clearTimeout(vnode.state.zoomTimer);
            vnode.state.zoomTimer = setTimeout(() => {
                vnode.state.zoomTimer = null;
                if (vnode.state.removed) return;
                vnode.state.zoom = zoom;
                m.redraw();
            }, ZOOM_SETTLE_MS);
        });
        watchZoom();
        // ChartsState.clear() drops the zoom and its subscribers: the chart
        // is drawn again from the start.
        vnode.state.clearCharts = () => {
            vnode.state.singleChartsState.clear();
            clearTimeout(vnode.state.zoomTimer);
            vnode.state.zoomTimer = null;
            vnode.state.zoom = null;
            watchZoom();
        };
        vnode.state.query = '';
        vnode.state.title = '';
        vnode.state.description = '';
        vnode.state.plot = null;
        vnode.state.loading = false;
        vnode.state.error = null;
        vnode.state.unitOverride = '';
        vnode.state.heatmapMode = false;
        vnode.state.heatmapData = null;
        // The parameters the heatmap was fetched with, for the panel.
        vnode.state.heatmapParams = null;
        vnode.state.heatmapLoading = false;
        vnode.state.samples = readViewState().time === 'raw';
        vnode.state.samplesLoaded = false;
        // The scope the view's queries read (see scope_text.js), and the
        // text of its field.
        vnode.state.scope = null;
        vnode.state.scopeText = '';
        // The query and scope of the data the chart draws: those of the
        // last query that succeeded.
        vnode.state.ranQuery = null;
        vnode.state.ranScope = null;
        // How the drawn data was fetched: 'section' for the section's own
        // fetch, else the rate mode of the view's own range query.
        vnode.state.drawnBy = 'section';
        vnode.state.fidelityOpen = readViewState().fidelity === true;
        vnode.state.fidelity = new FidelityRequests(fetchFidelity);
        vnode.state.cgroupsOpen = readViewState().contributors === true;
        vnode.state.contributors = new ContributorRequests(queryBaseline, undefined, baselineCatalog);
        vnode.state.meta = null;
        currentMetadata().then((meta) => {
            if (vnode.state.removed) return;
            vnode.state.meta = meta;
            m.redraw();
        }, () => {});
    },

    onremove(vnode) {
        vnode.state.removed = true;
        vnode.state.fidelity.abort();
        vnode.state.contributors.abort();
        clearTimeout(vnode.state.zoomTimer);
        vnode.state.singleChartsState.clear();
    },

    view(vnode) {
        const data = vnode.attrs.data;
        const chartId = vnode.attrs.chartId;
        const applyResultToPlot = vnode.attrs.applyResultToPlot;
        if (!data) return m('div', 'Loading...');

        if (!vnode.state.plot) {
            for (const group of data.groups || []) {
                for (const plot of collectGroupPlots(group)) {
                    if (plot.opts.id === chartId) {
                        // The section's query for it is still in flight:
                        // copy it once that lands.
                        if (plot.pending) return m('div.chart-loading', 'Loading\u2026');
                        // A copy: a rerun draws into it, not into the
                        // section's cached plot, which stays on the grid.
                        vnode.state.plot = { ...plot, opts: { ...plot.opts } };
                        vnode.state.query = plot.promql_query || '';
                        vnode.state.title = plot.opts.title || '';
                        vnode.state.description = plot.opts.description || '';
                        vnode.state.unitOverride = (plot.opts.format && plot.opts.format.unit_system) || '';
                        vnode.state.scope = plot.scope ?? null;
                        vnode.state.scopeText = scopeText(vnode.state.scope);
                        vnode.state.ranQuery = vnode.state.query;
                        vnode.state.ranScope = vnode.state.scope;
                        break;
                    }
                }
                if (vnode.state.plot) break;
            }
        }

        const plot = vnode.state.plot;
        if (!plot) return m('div.single-chart-view', m('p', `Chart "${chartId}" not found`));

        const st = vnode.state;

        const format = chartFormat(plot.opts.format, st.unitOverride);
        // The spec describes the data the chart draws: the scope of the last
        // query that succeeded, which the chart's own fetches (the Total
        // toggle, spectra) read. The Total toggle sums the chart's own total
        // query over the chart's own scope, so it is offered only while the
        // drawn data is the chart's own query over that scope.
        const own = st.ranQuery === plot.promql_query && sameScope(st.ranScope, plot.scope ?? null);
        const spec = {
            ...plot,
            scope: st.ranScope ?? undefined,
            promql_query_total: own ? plot.promql_query_total : undefined,
            opts: { ...plot.opts, title: st.title, description: st.description, format },
        };

        // The queries run with the section's cgroup, node, GPU and instance
        // selections applied, as the section's charts do, cgroup groups
        // included, until the query is edited. A histogram chart's
        // query runs as typed, with the node selection. `{ query, label }`
        // each, or null when the chart needs a cgroup selection.
        const effectiveQueries = (query = st.query) => {
            if (isHistogramPlot(plot)) {
                const node = getSelectedNode();
                return [{ query: node ? injectLabel(query, 'node', node) : query, label: null }];
            }
            const opts = {
                sectionRoute: vnode.attrs.sectionRoute || null,
                activeCgroupPattern: vnode.attrs.activeCgroupPattern || null,
                serviceName: data.metadata?.service_name || null,
            };
            return buildEffectiveQueries({ ...plot, promql_query: query }, opts);
        };

        // The parameters of the query that drew the chart: the heatmap's
        // while it is shown, else the section's fetch (as
        // processDashboardData built it: a histogram chart's quantile
        // query) until the view runs its own. undefined until the metadata
        // is in, null when there is no query to measure.
        const drawnParams = () => {
            if (!st.meta) return undefined;
            if (st.heatmapMode && st.heatmapParams) return st.heatmapParams;
            if (!st.ranQuery) return null;
            let params;
            if (st.drawnBy === 'section') {
                const queries = buildEffectiveQueries({ ...plot, promql_query: st.ranQuery }, {
                    sectionRoute: vnode.attrs.sectionRoute || null,
                    activeCgroupPattern: vnode.attrs.activeCgroupPattern || null,
                    serviceName: data.metadata?.service_name || null,
                });
                params = queries && chartQueryParams(plot, queries, st.meta);
            } else {
                const queries = effectiveQueries(st.ranQuery);
                params = queries && rangeQueryParams(queries[0].query, st.meta, st.drawnBy, st.ranScope ?? null);
            }
            return params || null;
        };

        // Resolves to whether the query ran and its result was drawn.
        const executeQuery = async () => {
            if (!st.query.trim() || st.loading) return false;
            st.loading = true;
            st.error = null;
            let ok = false;

            try {
                const queries = effectiveQueries();
                if (queries == null) {
                    st.error = 'This chart needs a cgroup selection';
                } else {
                    const response = await runCgroupVariants(queries, (q) => executePromQLRangeQuery(
                        q, undefined, undefined, st.samples ? 'raw' : 'grid', st.scope));
                    if (st.removed) return false;
                    if (response.status === 'success' && response.data && response.data.result) {
                        applyResultToPlot(plot, response);
                        st.clearCharts();
                        ok = true;
                        st.ranQuery = st.query;
                        st.ranScope = st.scope;
                        st.drawnBy = st.samples ? 'raw' : 'grid';
                        // An empty result draws nothing; say so, and mention
                        // the scope when there is one, since an edit may have
                        // pointed it elsewhere.
                        if (response.data.result.length === 0) {
                            st.error = st.scope != null
                                ? 'The query returned no series from the sources in its scope.'
                                : 'The query returned no series.';
                        }
                    } else {
                        st.error = response.error || 'Query returned no data';
                    }
                }
            } catch (e) {
                st.error = e.message || 'Query failed';
            }

            st.loading = false;
            m.redraw();
            return ok;
        };

        const applyFields = () => {
            st.singleChartsState.charts.forEach(chart => {
                chart.spec = spec;
                chart.configureChartByType();
            });
        };

        const isHistogram = isHistogramPlot(plot);
        const canShowSamples = !isHistogram && plot.promql_query != null;

        // The section's cached data is on the grid; a view opened with
        // samples on runs its query once in raw mode.
        // A switch whose query fails leaves the chart, and the mode, as they
        // were; a view opened with samples on whose query fails shows the
        // section's grid data, so it is in grid mode.
        const setSamples = async (on) => {
            const was = st.samples;
            st.samples = on;
            st.samplesLoaded = true;
            const ok = await executeQuery();
            // The view is gone (the route changed while the query ran): the
            // URL belongs to the new route.
            if (st.removed) return;
            if (!ok) st.samples = on === was ? false : was;
            writeViewState({ time: st.samples ? 'raw' : null });
        };

        if (canShowSamples && st.samples && !st.samplesLoaded) {
            setSamples(true);
        } else if (!canShowSamples && st.samples) {
            st.samples = false;
            writeViewState({ time: null });
        }

        const toggleSamples = () => setSamples(!st.samples);

        // Take the scope field's text as the scope and run the query with
        // it; if the query fails, the scope stays as it was. A heatmap
        // fetched under the old scope is discarded; in heatmap mode it is
        // fetched again under the new one. Ignored while a query or a
        // heatmap is loading, so one answer cannot replace another's.
        const busy = () => st.loading || st.heatmapLoading;
        const applyScope = async () => {
            if (busy()) return;
            const scope = parseScopeText(st.scopeText);
            st.scopeText = scopeText(scope);
            if (sameScope(scope, st.scope)) return;
            // With no query to run, the chart would keep the old scope's
            // data while its spec named the new one.
            if (!st.query.trim()) {
                st.error = 'Enter a query to read with the new scope.';
                st.scopeText = scopeText(st.scope);
                return;
            }
            const previous = st.scope;
            st.scope = scope;
            const heatmap = st.heatmapMode;
            if (heatmap) {
                st.heatmapMode = false;
                st.singleChartsState.resetAll();
            }
            const ok = await executeQuery();
            if (st.removed) return;
            if (!ok) {
                st.scope = previous;
                st.scopeText = scopeText(previous);
            } else {
                st.heatmapData = null;
                st.heatmapParams = null;
            }
            if (heatmap) await toggleHeatmap();
        };

        const toggleHeatmap = async () => {
            if (busy()) return;
            if (st.heatmapMode) {
                st.heatmapMode = false;
                st.singleChartsState.resetAll();
                st.clearCharts();
                m.redraw();
                return;
            }
            if (!st.heatmapData) {
                st.heatmapLoading = true;
                m.redraw();
                const heatmapPlot = { ...plot, scope: st.ranScope };
                st.heatmapData = await fetchHeatmapForPlot(heatmapPlot);
                st.heatmapParams = st.heatmapData
                    ? heatmapQueryParams(heatmapPlot, await currentMetadata())
                    : null;
                st.heatmapLoading = false;
            }
            if (st.heatmapData) {
                st.heatmapMode = true;
                st.singleChartsState.resetAll();
                st.clearCharts();
            }
            m.redraw();
        };

        const hasSelection = st.singleChartsState.hasActiveSelection();

        let chartSpec = spec;
        if (st.heatmapMode && st.heatmapData) {
            chartSpec = buildHistogramHeatmapSpec(spec, st.heatmapData);
        }
        // The chart's axis spans the range its data was queried over, not
        // the data's own extent, so a stretch with no sample shows as blank
        // at its place, where the panel names it. A heatmap's x axis is of
        // time too (only its y axis is of categories), pinned the same way.
        const drawn = drawnParams();
        if (drawn) chartSpec = { ...chartSpec, time_range: [drawn.start, drawn.end] };
        // Over the part of the axis the settled zoom shows.
        const fidelityParams = () => (drawn ? zoomedParams(drawn, st.zoom) : drawn);

        // The Top cgroups panel reads the pair of the query that drew the
        // chart, as the section ran it (its node selection applied), over
        // the range in view. It is offered once the baseline's metric
        // catalog lists the per-cgroup metric, when that catalog covers just
        // the chart's recording (no scope and no instance: one recording,
        // or a comparison's baseline); in a combined view, where it covers
        // every recording, once a probe over the drawn range finds the
        // chart's recording's per-cgroup series. Not in heatmap mode: a
        // heatmap is of a histogram, which has no pair.
        const ranQueries = st.ranQuery && !isHistogram ? effectiveQueries(st.ranQuery) : null;
        const contributorMatch = ranQueries && ranQueries.length === 1
            ? matchPair(ranQueries[0].query) : null;
        const inView = drawn ? zoomedParams(drawn, st.zoom) : null;
        const interval = nativeInterval(st.meta);
        const contributorParams = inView
            ? { start: inView.start, end: inView.end, scope: st.ranScope ?? null, interval } : null;
        const scoped = Array.isArray(st.ranScope) && st.ranScope.length > 0;
        const catalog = !scoped && !vnode.attrs.instance;
        st.contributors.probe(contributorMatch,
            drawn ? { start: drawn.start, end: drawn.end, scope: st.ranScope ?? null, interval, catalog } : null,
            () => m.redraw());

        return m('div.single-chart-view', [
            m('div.section-header-row', [
                m('h1.section-title', 'Single Chart View'),
                m('div.section-actions', [
                    hasSelection && m('button.section-action-btn', {
                        onclick: () => { st.singleChartsState.resetAll(); m.redraw(); },
                    }, 'RESET SELECTION'),
                    canShowSamples && m('button.section-action-btn', {
                        onclick: toggleSamples,
                        disabled: st.loading,
                        title: st.samples
                            ? 'Show points on the step grid'
                            : 'Show a point at each sample\'s own timestamp',
                    }, st.samples ? 'SHOW ALIGNED' : 'SHOW SAMPLES'),
                    isHistogram && m('button.section-action-btn', {
                        onclick: toggleHeatmap,
                        disabled: busy(),
                    }, st.heatmapLoading ? 'LOADING...' : (st.heatmapMode ? 'SHOW PERCENTILES' : 'SHOW HEATMAP')),
                ]),
            ]),
            m('div.single-chart-container', [
                m('div.chart-wrapper', [
                    m(ChartView, { spec: chartSpec, chartsState: st.singleChartsState, interval: data.interval }),
                ]),
            ]),
            canShowSamples && st.samples && m('p.chart-description',
                'Each point is at a sample\'s own timestamp. Where the query combines series, '
                + 'each contributes its latest sample, held no longer than the gap to its previous '
                + 'sample and at most two steps or twice the longest sampling interval of the '
                + 'metrics the query reads, whichever is longer.'),
            m('div.single-chart-fields', [
                fieldRow('Title', st.title, (e) => { st.title = e.target.value; }, applyFields),
                fieldRow('Description', st.description, (e) => { st.description = e.target.value; }, applyFields),
            ]),
            // Charts with no promql_query (e.g. the jitter pseudo-metric — data
            // is precomputed client-side, nothing to re-run) get no query box:
            // an empty, unexecutable editor is just confusing chrome.
            plot.promql_query != null && m('div.single-chart-query', [
                m('label', 'PromQL Query'),
                m('div.query-input-wrapper', [
                    m('textarea.query-input', {
                        value: st.query,
                        oninput: (e) => { st.query = e.target.value; },
                        onkeydown: (e) => {
                            if (e.key === 'Enter' && e.ctrlKey) executeQuery();
                        },
                        rows: 2,
                    }),
                    m('div.query-controls', [
                        m('button.execute-btn', {
                            onclick: executeQuery,
                            disabled: st.loading,
                        }, st.loading ? 'Running...' : 'Execute (Ctrl+Enter)'),
                        unitSelector(st.unitOverride, (v) => {
                            st.unitOverride = v;
                            st.clearCharts();
                        }),
                    ]),
                ]),
                // A chart of a combined view reads its recording's sources;
                // the field lists their uuids. Apply, Remove and Reset set
                // the view's scope and run the query again.
                (plot.scope != null || st.scope != null) && m('div.single-chart-field.scope-field', [
                    m('label', 'Scope'),
                    m('div.field-input-row', [
                        m('input.field-input', {
                            type: 'text',
                            value: st.scopeText,
                            placeholder: 'every recording',
                            title: 'The uuids of the sources the query reads, separated by commas. '
                                + 'Empty reads every recording.',
                            oninput: (e) => { st.scopeText = e.target.value; },
                            onkeydown: (e) => { if (e.key === 'Enter') applyScope(); },
                        }),
                        m('button.field-apply-btn', { onclick: applyScope, disabled: busy() }, 'Apply'),
                        st.scope != null && m('button.field-apply-btn', {
                            disabled: busy(),
                            onclick: () => { st.scopeText = ''; return applyScope(); },
                            title: 'Read every recording',
                        }, 'Remove'),
                        !sameScope(st.scope, plot.scope ?? null) && m('button.field-apply-btn', {
                            disabled: busy(),
                            onclick: () => { st.scopeText = scopeText(plot.scope); return applyScope(); },
                            title: 'The chart\'s own scope',
                        }, 'Reset'),
                    ]),
                ]),
                st.error && m('div.error-message', st.error),
            ]),
            plot.promql_query != null && m(FidelityPanel, {
                open: st.fidelityOpen,
                onToggle: (open) => {
                    st.fidelityOpen = open;
                    writeViewState({ fidelity: open || null });
                },
                requests: st.fidelity,
                params: fidelityParams(),
                // The view draws the baseline only, so the panel describes it.
                recording: vnode.attrs.comparing
                    ? 'Describes the baseline recording, which this chart draws.'
                    : null,
            }),
            contributorMatch && m(ContributorPanel, {
                open: st.cgroupsOpen,
                onToggle: (open) => {
                    st.cgroupsOpen = open;
                    writeViewState({ contributors: open || null });
                },
                requests: st.contributors,
                params: contributorParams,
                recording: contributorRecording(vnode.attrs),
            }),
        ]);
    },
};

// The line naming the recording the Top cgroups panel reads: the baseline
// in a comparison (the view draws it alone), the section's recording in a
// combined view of several, nothing for a single recording.
export const contributorRecording = ({ comparing, instance }) => {
    if (comparing) return 'Values from the baseline recording, which this chart draws.';
    if (instance) return `Values from ${instance}, the recording this chart reads.`;
    return null;
};

// Two scopes are the same when they list the same uuids, in any order.
const sameScope = (a, b) => scopeText(a && [...a].sort()) === scopeText(b && [...b].sort());
