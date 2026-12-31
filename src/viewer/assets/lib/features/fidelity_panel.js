// The expanded chart's Fidelity panel: how faithfully the chart shows the
// samples behind it (dashboard::fidelity, `/api/v1/fidelity` on the server,
// Viewer::fidelity in the WASM viewer).
//
// Closed by default, and closed it sends nothing. Open, it asks once with
// the parameters of the range query that drew the chart (data.js
// `chartQueryParams` / `rangeQueryParams`), and once more whenever they
// change: a zoom, a step, a rerun of the query.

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

const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;

// One degraded reason (`Fidelity.degraded[i]`) in plain words.
export const reasonText = (d) => {
    switch (d.reason) {
    case 'coarse':
        return `Read every ${formatSpan(d.median_interval)}, drawn every `
            + `${formatSpan(d.plotted_step)}: most points of ${d.selector} fall between two samples.`;
    case 'few_samples':
        return d.samples === 0
            ? `No sample of ${d.selector} in view: what is drawn comes from samples outside it.`
            : `Only one sample of ${d.selector} in view.`;
    case 'gaps':
        return `${d.selector} misses samples in ${plural(d.count, 'place', 'places')} the chart can show.`;
    case 'jitter':
        return `${d.selector} is read at irregular times: intervals vary by up to `
            + `${formatSpan(d.jitter)} around ${formatSpan(d.median_interval)}.`;
    default:
        return `${d.selector || 'The query'}: ${d.reason}.`;
    }
};

// Why one selector of `Fidelity.unknown` could not be judged.
export const unknownText = (m) => {
    if (m.kind === 'gauge_histogram') {
        return `${m.selector} is a gauge histogram, whose sample times cannot be read.`;
    }
    if (m.kind === 'unknown') {
        return `The recording holds no metric named ${m.selector}.`;
    }
    if (!m.measured) return `The sample times of ${m.selector} could not be read.`;
    return `No sample of ${m.selector} in or near the view to measure an interval from.`;
};

const STATISTIC = {
    point: () => 'the query\'s value at one evaluation',
    median: (f) => `the median of ${Number(f.evaluations_per_point.toFixed(1))} evaluations, `
        + 'with their spread and min/max',
    heatmap: () => 'one column of the heatmap',
};

const MAX_GAPS = 5;

// What the panel says for a `Fidelity` (`data`): `{ verdict, headline,
// reasons, summary, rows }`. `reasons` are the lines under the headline;
// `summary` is `[label, value]` pairs; `rows` one per selector.
export const fidelityText = (f) => {
    const bySelector = new Map(f.metrics.map((m) => [m.selector, m]));
    let headline;
    let reasons;
    if (f.verdict === 'degraded') {
        headline = 'This chart does not show its samples faithfully.';
        reasons = f.degraded.map(reasonText);
    } else if (f.verdict === 'unknown') {
        headline = 'How faithful this chart is cannot be told.';
        reasons = f.metrics.length === 0
            ? ['The query reads no recorded metric.']
            : f.unknown.map((s) => unknownText(bySelector.get(s) || { selector: s, measured: false }));
    } else {
        headline = 'This chart shows its samples faithfully.';
        reasons = [];
    }
    const summary = [
        ['A point is', (STATISTIC[f.statistic] || STATISTIC.point)(f)],
        ['Points drawn every', formatSpan(f.plotted_step)],
    ];
    if (f.samples_per_point != null && f.coarsest) {
        summary.push(['Samples per point', `${Number(f.samples_per_point.toPrecision(2))} (${f.coarsest})`]);
    }
    if (f.evaluated_at) {
        summary.push(['Evaluated at', `the samples of ${f.evaluated_at}: the query reads two cadences`]);
    }
    const rows = f.metrics.map((m) => {
        const gaps = m.gaps.slice(0, MAX_GAPS)
            .map((g) => `${formatInstant(g.start)}–${formatInstant(g.end)} (${formatSpan(g.interval)})`);
        if (m.gaps.length > MAX_GAPS) gaps.push(`and ${m.gaps.length - MAX_GAPS} more`);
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
        if (!open || !params) return;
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
// chart's query parameters or null, recording: a line naming the recording
// described, or null }.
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
        if (!params) {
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
                    m('thead', m('tr', ['Selector', 'Kind', 'Samples in view', 'Median interval',
                        'Shortest', 'Longest', 'Jitter', 'Gaps'].map((h) => m('th', h)))),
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
