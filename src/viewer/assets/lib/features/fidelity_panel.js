// The expanded chart's Fidelity panel: how faithfully the chart shows the
// samples behind it (dashboard::fidelity, `/api/v1/fidelity` on the server,
// Viewer::fidelity in the WASM viewer).
//
// Closed by default, and closed it sends nothing. Open, it asks once with
// the parameters of the query that drew the chart (data.js
// `chartQueryParams`, `heatmapQueryParams`, `rangeQueryParams`) over the
// part of it in view (`zoomedParams`), and once more whenever those change:
// a zoom of the chart (debounced by the view), a rerun of its query, the
// heatmap toggled. A request that failed is sent again when the panel is
// closed and opened.

// A duration in seconds, as the viewer writes one (`250ms`, `1.8s`, `1m30s`,
// `2h5m`): milliseconds below a second, a tenth of a second below ten.
export const formatSpan = (s) => {
    if (!Number.isFinite(s)) return '–';
    if (s <= 0) return '0s';
    if (s < 1) {
        const ms = s * 1000;
        return ms < 1 ? '<1ms' : `${Number(ms.toPrecision(3))}ms`;
    }
    if (s < 10) return `${Number(s.toFixed(1))}s`;
    const total = Math.round(s);
    const h = Math.floor(total / 3600);
    const m = Math.floor((total % 3600) / 60);
    const sec = total % 60;
    if (h > 0) return m > 0 ? `${h}h${m}m` : `${h}h`;
    if (m > 0) return sec > 0 ? `${m}m${sec}s` : `${m}m`;
    return `${sec}s`;
};

// An instant (Unix seconds) as the time bar writes one: local HH:MM:SS,
// with milliseconds when it has any.
export const formatInstant = (t) => {
    if (!Number.isFinite(t)) return '–';
    const d = new Date(t * 1000);
    const pad = (n, w = 2) => String(n).padStart(w, '0');
    const base = `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
    const ms = d.getMilliseconds();
    return ms === 0 ? base : `${base}.${pad(ms, 3)}`;
};

// How long a chart's zoom must stay still before the panel asks about the
// new window, as app.js waits before a display-mode drill-down.
export const ZOOM_SETTLE_MS = 300;

const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;

// A counter's read has no point at its first row and a histogram's none at
// its first two, so their counts are not of samples (dashboard::fidelity
// `Cadence::samples`).
const countsRows = (kind) => kind !== 'counter' && kind !== 'histogram';

// The parameters of a chart's query (`params`) over the part of it the
// chart shows: `axis`, `[start, end]` in seconds, when the chart's axis
// spans less than the queried range (a per-entity heatmap's columns; the
// expanded chart pins every other axis to `params`' range), narrowed by
// `zoom` as ChartsState holds it (`startValue`/`endValue` in ms, or
// `start`/`end` percentages of the axis). The range the data was fetched
// over is kept as `drawnStart`/`drawnEnd`, since the chart is not fetched
// again on a zoom and its points keep their bucket width. `params` itself
// when that is the whole range.
export const zoomedParams = (params, zoom, axis = null) => {
    if (!params) return params;
    let from = params.start;
    let to = params.end;
    if (Array.isArray(axis) && Number.isFinite(axis[0]) && Number.isFinite(axis[1]) && axis[1] > axis[0]) {
        from = Math.max(axis[0], params.start);
        to = Math.min(axis[1], params.end);
        if (!(to > from)) {
            from = params.start;
            to = params.end;
        }
    }
    let start = from;
    let end = to;
    if (zoom && Number.isFinite(zoom.startValue) && Number.isFinite(zoom.endValue)) {
        start = zoom.startValue / 1000;
        end = zoom.endValue / 1000;
    } else if (zoom && Number.isFinite(zoom.start) && Number.isFinite(zoom.end)) {
        const span = to - from;
        start = from + (zoom.start / 100) * span;
        end = from + (zoom.end / 100) * span;
    }
    start = Math.max(start, params.start);
    end = Math.min(end, params.end);
    if (!(end > start) || (start <= params.start && end >= params.end)) return params;
    return { ...params, start, end, drawnStart: params.start, drawnEnd: params.end };
};

// One degraded reason (`Fidelity.degraded[i]`) in plain words.
export const reasonText = (d) => {
    switch (d.reason) {
    case 'coarse': {
        const n = Math.round(d.median_interval / d.plotted_step);
        return `Read every ${formatSpan(d.median_interval)}, drawn every `
            + `${formatSpan(d.plotted_step)}: about one point in ${n} is at a sample of `
            + `${d.selector}, and the others fall between two.`;
    }
    case 'few_samples':
        if (!countsRows(d.kind)) return `Too few samples of ${d.selector} in view to draw a line.`;
        return d.samples === 0
            ? `No sample of ${d.selector} in view: anything drawn comes from samples outside it.`
            : `Only one sample of ${d.selector} in view.`;
    case 'gaps':
        return `${d.selector} misses samples in ${plural(d.count, 'place', 'places')} the chart can show.`;
    case 'missing_before': {
        // A counter's or a histogram's first sample is estimated from the
        // first point its read has (dashboard::fidelity `first_sample`).
        const first = countsRows(d.kind)
            ? formatInstant(d.first) : `about ${formatInstant(d.first)}`;
        // The read stopped short of the recording's start: samples may
        // come before the view.
        if (d.from != null) {
            return `No sample of ${d.selector} between ${formatInstant(d.from)} and ${first}.`;
        }
        return countsRows(d.kind)
            ? `No sample of ${d.selector} before ${first}.`
            : `The samples of ${d.selector} start at ${first}.`;
    }
    case 'missing_after':
        if (d.to != null) {
            return `No sample of ${d.selector} between ${formatInstant(d.last)} and `
                + `${formatInstant(d.to)}.`;
        }
        return `No sample of ${d.selector} after ${formatInstant(d.last)}.`;
    case 'jitter':
        return `${d.selector} is read at irregular times: 95% of its intervals, gaps aside, `
            + `are within ${formatSpan(d.jitter)} of ${formatSpan(d.median_interval)}.`;
    default:
        return `${d.selector || 'The query'}: ${d.reason}.`;
    }
};

// Why one selector of `Fidelity.unknown` could not be judged.
export const unknownText = (m) => {
    if (m.kind === 'gauge_histogram') {
        return `${m.selector} is a gauge histogram, whose sample times cannot be read.`;
    }
    if (m.kind === 'pattern') {
        return `${m.selector} is a pattern on the metric name, which cannot be resolved `
            + 'to the metrics it matches.';
    }
    if (m.kind === 'absent') {
        return `The recording holds no metric named ${m.selector}.`;
    }
    if (!m.measured) return `The sample times of ${m.selector} could not be read.`;
    if (!countsRows(m.kind)) {
        return `Too few samples of ${m.selector} in or near the view to measure an interval.`;
    }
    return `No sample of ${m.selector} in or near the view to measure an interval from.`;
};

// A name the recording does not hold, beside a selector that was measured.
export const absentText = (s) =>
    `The recording holds no metric named ${s}, so it draws nothing; the other selectors are judged.`;

const STATISTIC = {
    point: () => 'the query\'s value at one evaluation',
    median: (f) => `the median of ${Number(f.evaluations_per_point.toFixed(1))} evaluations, `
        + 'with their spread and min/max',
    heatmap: () => 'one column of the heatmap',
};

const MAX_GAPS = 5;

// What the panel says for a `Fidelity` (`data`): `{ verdict, headline,
// reasons, summary, rows }`. `reasons` are the lines under the headline:
// each degraded reason, then why each unknown selector could not be judged,
// then each absent name; `summary` is `[label, value]` pairs; `rows` one per
// selector.
export const fidelityText = (f) => {
    const bySelector = new Map(f.metrics.map((m) => [m.selector, m]));
    const unknown = (f.unknown || [])
        .map((s) => unknownText(bySelector.get(s) || { selector: s, measured: false }));
    const absent = (f.absent || []).map(absentText);
    let headline;
    let reasons;
    if (f.verdict === 'degraded') {
        headline = 'This chart does not show its samples faithfully.';
        reasons = [...f.degraded.map(reasonText), ...unknown, ...absent];
    } else if (f.verdict === 'unknown') {
        headline = 'How faithful this chart is cannot be told.';
        reasons = f.metrics.length === 0
            ? ['The query reads no recorded metric.']
            : [...unknown, ...absent];
    } else {
        headline = 'This chart shows its samples faithfully.';
        reasons = absent;
    }
    const summary = [
        ['A point is', (STATISTIC[f.statistic] || STATISTIC.point)(f)],
        ['Points drawn every', formatSpan(f.plotted_step)],
    ];
    if (f.samples_per_point != null && f.coarsest) {
        summary.push(['Samples per point', `${Number(f.samples_per_point.toPrecision(2))} (${f.coarsest})`]);
    }
    if (f.per_row) {
        summary.push(['Drawn at', `each row of ${f.per_row} that holds observations, whatever the step`]);
    }
    if (f.stride != null) {
        summary.push(['Drawn at', `one point per ${formatSpan(f.stride)} window (the stride), whatever the step`]);
    }
    if (f.evaluated_at) {
        summary.push(['Evaluated at', `the samples of ${f.evaluated_at}: the query reads two cadences`]);
    }
    const rows = f.metrics.map((m) => {
        const range = (g) => `${formatInstant(g.start)}–${formatInstant(g.end)}`;
        const gaps = m.gaps.slice(0, MAX_GAPS)
            .map((g) => `${range(g)} (${formatSpan(g.interval)})`);
        if (m.gaps.length > MAX_GAPS) gaps.push(`and ${m.gaps.length - MAX_GAPS} more`);
        // A counter's or a histogram's first sample is an estimate. A
        // stretch the read stopped inside (`cut`) may go on past the view.
        if (m.missing_before) {
            let what = m.missing_before.cut ? 'none in this stretch; before it, unknown' : 'none before';
            if (!countsRows(m.kind)) what += '; start estimated';
            gaps.unshift(`${range(m.missing_before)} (${what})`);
        }
        if (m.missing_after) {
            const what = m.missing_after.cut ? 'none in this stretch; after it, unknown' : 'none after';
            gaps.push(`${range(m.missing_after)} (${what})`);
        }
        const span = (v) => (v == null ? '–' : formatSpan(v));
        return {
            selector: m.selector,
            kind: m.kind.replace('_', ' '),
            samples: m.measured ? String(m.samples) : '–',
            median: span(m.median_interval),
            shortest: span(m.min_interval),
            longest: span(m.max_interval),
            jitter: span(m.jitter),
            gaps: m.measured ? (gaps.length ? gaps : ['none']) : ['–'],
        };
    });
    return { verdict: f.verdict, headline, reasons, summary, rows };
};

// The request state of one panel. `update(open, params)` is called on every
// redraw: closed, it does nothing; open, it fetches when `params` differ
// from the last fetched (and drops an answer to an older request).
export class FidelityRequests {
    constructor(fetch) {
        this.fetch = fetch;
        this.key = null;
        this.status = 'idle';
        this.data = null;
        this.error = null;
        this.controller = null;
    }

    update(open, params, onDone = () => {}) {
        if (!open) {
            // Closed after an error: opening again asks again.
            if (this.status === 'error') {
                this.key = null;
                this.status = 'idle';
            }
            return;
        }
        if (!params) return;
        const key = JSON.stringify(params);
        if (key === this.key) return;
        this.key = key;
        if (this.controller) this.controller.abort();
        const controller = typeof AbortController !== 'undefined' ? new AbortController() : null;
        this.controller = controller;
        this.status = 'loading';
        Promise.resolve()
            .then(() => this.fetch(params, controller?.signal))
            .then((res) => {
                if (this.key !== key) return;
                if (res && res.status === 'success') {
                    this.status = 'ok';
                    this.data = res.data;
                    this.error = null;
                } else {
                    this.status = 'error';
                    this.error = res?.error || 'no answer';
                }
            }, (e) => {
                if (this.key !== key || e?.name === 'AbortError') return;
                this.status = 'error';
                this.error = e?.message || String(e);
            })
            .finally(() => { if (this.key === key) onDone(); });
    }

    abort() {
        if (this.controller) this.controller.abort();
        this.key = null;
    }
}

// attrs: { open, onToggle(open), requests: FidelityRequests, params: the
// chart's query parameters, null when it has none, undefined while they are
// not known yet, recording: a line naming the recording described, or
// null }.
export const FidelityPanel = {
    view(vnode) {
        const { open, onToggle, requests, params, recording } = vnode.attrs;
        requests.update(open, params, () => m.redraw());
        const header = m('button.fidelity-toggle', {
            'aria-expanded': open ? 'true' : 'false',
            onclick: () => onToggle(!open),
        }, `${open ? '▾' : '▸'} Fidelity`);
        if (!open) return m('section.fidelity-panel.closed', header);
        let body;
        if (params === undefined) {
            body = m('p.fidelity-note', 'Measuring…');
        } else if (!params) {
            body = m('p.fidelity-note', 'This chart has no query to measure.');
        } else if (requests.status === 'error') {
            body = m('p.fidelity-error', `Fidelity could not be measured: ${requests.error}`);
        } else if (requests.status !== 'ok' || !requests.data) {
            body = m('p.fidelity-note', 'Measuring…');
        } else {
            const t = fidelityText(requests.data);
            body = [
                m(`p.fidelity-verdict.${t.verdict}`, t.headline),
                t.reasons.length > 0 && m('ul.fidelity-reasons', t.reasons.map((r) => m('li', r))),
                m('dl.fidelity-summary', t.summary.flatMap(([k, v]) => [m('dt', k), m('dd', v)])),
                t.rows.length > 0 && m('table.fidelity-table', [
                    m('thead', m('tr', ['Selector', 'Kind', 'Points read in view', 'Median interval',
                        'Shortest', 'Longest', 'Jitter (p95)', 'Gaps'].map((h) => m('th', h)))),
                    m('tbody', t.rows.map((r) => m('tr', [
                        m('td.selector', r.selector), m('td', r.kind), m('td.num', r.samples),
                        m('td.num', r.median), m('td.num', r.shortest), m('td.num', r.longest),
                        m('td.num', r.jitter), m('td', r.gaps.map((g) => m('div', g))),
                    ]))),
                ]),
            ];
        }
        return m('section.fidelity-panel.open', [
            header,
            recording && m('p.fidelity-recording', recording),
            body,
        ]);
    },
};
