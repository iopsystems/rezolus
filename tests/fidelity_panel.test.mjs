// The expanded chart's Fidelity panel (features/fidelity_panel.js): closed,
// it sends nothing; open, it sends one request with the parameters of the
// chart's own query (data.js chartQueryParams, checked against what
// processDashboardData sends), and one more for each range or step change.
// And the words it uses for each reason.
import { test } from 'node:test';
import assert from 'node:assert';
import {
    createDataApi, setDisplayMode, setStepOverride, setRangeOverride, clearDisplayTiles,
} from '../src/viewer/assets/lib/data.js';
import { ViewerApi } from '../src/viewer/assets/lib/viewer_api.js';
import {
    FidelityPanel, FidelityRequests, fidelityText, reasonText, unknownText, formatSpan,
} from '../src/viewer/assets/lib/features/fidelity_panel.js';
import { parseViewState, applyViewState } from '../src/viewer/assets/lib/ui/url_state.js';

const meta = { minTime: 1000, maxTime: 1600, interval: 1 };

const section = (plots) => ({ groups: [{ name: 'g', subgroups: [{ plots }] }] });

const linePlot = () => ({
    promql_query: 'sum(irate(cpu_usage[5m]))',
    scope: ['u1'],
    opts: { id: 'c1', type: 'line', title: 'CPU' },
});

// A data API whose range query, display query and fidelity request are
// recorded instead of sent.
const recorder = () => {
    const calls = { range: [], display: [], fidelity: [] };
    const api = createDataApi({
        getMetadata: async () => ({ status: 'success', data: meta }),
        queryRange: async (query, start, end, step, captureId, signal, rateMode, scope) => {
            calls.range.push({ query, start, end, step, rateMode, scope });
            return { status: 'success', data: { resultType: 'matrix', result: [] } };
        },
        getFidelity: async (query, start, end, step, opts) => {
            calls.fidelity.push({ query, start, end, step, points: opts.points, rateMode: opts.rateMode, scope: opts.scope });
            return { status: 'success', data: null };
        },
    });
    return { api, calls };
};

const reset = () => {
    setDisplayMode(false);
    setStepOverride(null);
    setRangeOverride(null);
    clearDisplayTiles();
};

test('a chart drawn by a plain range query is measured with its parameters', async () => {
    reset();
    const { api, calls } = recorder();
    const plot = linePlot();
    await api.processDashboardData(section([plot]), null, '/cpu');
    assert.strictEqual(calls.range.length, 1);
    const sent = calls.range[0];

    const params = api.chartQueryParams(plot, api.buildEffectiveQueries(plot, { sectionRoute: '/cpu' }), meta);
    assert.deepStrictEqual(params, { ...sent, points: null });

    await api.fetchFidelity(params);
    assert.deepStrictEqual(calls.fidelity, [{ ...sent, points: null }]);
});

test('a chart drawn by a display query is measured with its budget', async () => {
    reset();
    setDisplayMode(true);
    const { api, calls } = recorder();
    const original = ViewerApi.queryRangeDisplay;
    ViewerApi.queryRangeDisplay = async (query, start, end, step, opts) => {
        calls.display.push({ query, start, end, step, points: opts.points, scope: opts.scope });
        return { json: { status: 'error', error: 'not here' } };
    };
    try {
        const plot = linePlot();
        await api.processDashboardData(section([plot]), null, '/cpu');
        assert.strictEqual(calls.display.length, 1);
        const sent = calls.display[0];
        const params = api.chartQueryParams(plot, api.buildEffectiveQueries(plot, { sectionRoute: '/cpu' }), meta);
        assert.deepStrictEqual(params, { ...sent, rateMode: 'grid' });
        assert.ok(params.points > 0);
    } finally {
        ViewerApi.queryRangeDisplay = original;
        reset();
    }
});

test('a query the view ran itself is measured as a plain range query', () => {
    reset();
    const { api } = recorder();
    assert.deepStrictEqual(api.rangeQueryParams('x', meta, 'raw', ['u2']), {
        query: 'x', start: 1000, end: 1600, step: 1, points: null, rateMode: 'raw', scope: ['u2'],
    });
});

// A hyperscript stub: enough for the panel's view to run under node.
const installM = () => {
    const m = (sel, attrs, ...children) => ({ sel, attrs, children });
    m.redraw = () => {};
    globalThis.m = m;
};

const flush = () => new Promise((r) => setTimeout(r, 0));

test('a closed panel sends nothing, and an open one one request per change', async () => {
    reset();
    installM();
    const { api, calls } = recorder();
    const plot = linePlot();
    const queries = api.buildEffectiveQueries(plot, { sectionRoute: '/cpu' });
    const requests = new FidelityRequests(api.fetchFidelity);
    const render = (open) => FidelityPanel.view({
        attrs: {
            open,
            onToggle: () => {},
            requests,
            params: api.chartQueryParams(plot, queries, meta),
            recording: null,
        },
    });

    for (let i = 0; i < 5; i++) render(false);
    await flush();
    assert.strictEqual(calls.fidelity.length, 0);

    // Opened: one request, however often the view is drawn.
    for (let i = 0; i < 5; i++) render(true);
    await flush();
    assert.strictEqual(calls.fidelity.length, 1);
    assert.deepStrictEqual(calls.fidelity[0], {
        query: 'sum(irate(cpu_usage[5m]))', start: 1000, end: 1600, step: 1,
        points: null, rateMode: 'grid', scope: ['u1'],
    });

    // A zoom: one more, for the new range.
    setRangeOverride({ start: 1100, end: 1200 });
    render(true);
    render(true);
    await flush();
    assert.strictEqual(calls.fidelity.length, 2);
    assert.deepStrictEqual([calls.fidelity[1].start, calls.fidelity[1].end], [1100, 1200]);

    // A step change: one more.
    setStepOverride(10);
    render(true);
    render(true);
    await flush();
    assert.strictEqual(calls.fidelity.length, 3);
    assert.strictEqual(calls.fidelity[2].step, 10);

    // Closed again, a change sends nothing.
    setStepOverride(30);
    render(false);
    await flush();
    assert.strictEqual(calls.fidelity.length, 3);
    reset();
});

test('the panel shows what it was answered, and a failed request', async () => {
    installM();
    const text = (node) => JSON.stringify(node);
    const failing = new FidelityRequests(async () => ({ status: 'error', error: 'step must be a positive number' }));
    const params = { query: 'x', start: 0, end: 1, step: 0, points: null, rateMode: 'grid', scope: null };
    const draw = (requests) => FidelityPanel.view({ attrs: { open: true, onToggle: () => {}, requests, params, recording: 'Describes the baseline recording, which this chart draws.' } });
    draw(failing);
    await flush();
    const out = text(draw(failing));
    assert.match(out, /Fidelity could not be measured: step must be a positive number/);
    assert.match(out, /Describes the baseline recording/);
});

test('each degraded reason in words', () => {
    assert.strictEqual(
        reasonText({ reason: 'coarse', selector: 'drive_temp', median_interval: 60, plotted_step: 1.8 }),
        'Read every 1m, drawn every 1.8s: most points of drive_temp fall between two samples.',
    );
    assert.strictEqual(
        reasonText({ reason: 'few_samples', selector: 'x', samples: 0 }),
        'No sample of x in view: what is drawn comes from samples outside it.',
    );
    assert.strictEqual(reasonText({ reason: 'few_samples', selector: 'x', samples: 1 }), 'Only one sample of x in view.');
    assert.strictEqual(
        reasonText({ reason: 'gaps', selector: 'cpu_usage', count: 1 }),
        'cpu_usage misses samples in 1 place the chart can show.',
    );
    assert.strictEqual(
        reasonText({ reason: 'gaps', selector: 'cpu_usage', count: 3 }),
        'cpu_usage misses samples in 3 places the chart can show.',
    );
    assert.strictEqual(
        reasonText({ reason: 'jitter', selector: 'x', jitter: 0.7, median_interval: 1 }),
        'x is read at irregular times: intervals vary by up to 700ms around 1s.',
    );
});

test('an unknown verdict says why', () => {
    assert.strictEqual(unknownText({ selector: 'occ', kind: 'gauge_histogram', measured: false }),
        'occ is a gauge histogram, whose sample times cannot be read.');
    assert.strictEqual(unknownText({ selector: 'a|b', kind: 'unknown', measured: false }),
        'The recording holds no metric named a|b.');
    assert.strictEqual(unknownText({ selector: 'rare', kind: 'gauge', measured: true, samples: 0 }),
        'No sample of rare in or near the view to measure an interval from.');
    const base = {
        step: 1, plotted_step: 1, statistic: 'point', evaluations_per_point: 1,
        evaluated_at: null, coarsest: null, samples_per_point: null, degraded: [],
    };
    const none = fidelityText({ ...base, metrics: [], verdict: 'unknown', unknown: [] });
    assert.deepStrictEqual(none.reasons, ['The query reads no recorded metric.']);
    assert.strictEqual(none.headline, 'How faithful this chart is cannot be told.');
});

test('a degraded answer reads as a headline, reasons, a summary and a row per selector', () => {
    const f = {
        step: 1, plotted_step: 60, statistic: 'point', evaluations_per_point: 1,
        evaluated_at: 'slow_g', coarsest: 'slow_g', samples_per_point: 1,
        metrics: [{
            metric: 'slow_g', selector: 'slow_g', kind: 'gauge', measured: true, samples: 11,
            first: 0, last: 600, median_interval: 60, min_interval: 60, max_interval: 120,
            jitter: 0, gaps: [{ start: 1140, end: 1260, interval: 120 }],
        }],
        verdict: 'degraded',
        degraded: [{ reason: 'gaps', selector: 'slow_g', count: 1 }],
        unknown: [],
    };
    const t = fidelityText(f);
    assert.strictEqual(t.headline, 'This chart does not show its samples faithfully.');
    assert.deepStrictEqual(t.reasons, ['slow_g misses samples in 1 place the chart can show.']);
    assert.deepStrictEqual(t.summary.map(([k]) => k), ['A point is', 'Points drawn every', 'Samples per point', 'Evaluated at']);
    assert.strictEqual(t.summary[1][1], '1m');
    assert.strictEqual(t.rows[0].median, '1m');
    assert.strictEqual(t.rows[0].longest, '2m');
    assert.match(t.rows[0].gaps[0], /\(2m\)$/);
    const ok = fidelityText({ ...f, verdict: 'faithful', degraded: [], evaluated_at: null });
    assert.strictEqual(ok.headline, 'This chart shows its samples faithfully.');
    assert.deepStrictEqual(ok.reasons, []);
});

test('durations are written as the viewer writes them', () => {
    assert.deepStrictEqual(
        [0.25, 1, 1.8, 12, 60, 90, 3600, 7500].map(formatSpan),
        ['250ms', '1s', '1.8s', '12s', '1m', '1m30s', '1h', '2h5m'],
    );
});

test('fidelity=1 in the link opens the panel', () => {
    assert.strictEqual(parseViewState('?fidelity=1').fidelity, true);
    assert.strictEqual(parseViewState('?from=x').fidelity, false);
    assert.strictEqual(applyViewState('?time=raw', { fidelity: true }), '?time=raw&fidelity=1');
    assert.strictEqual(applyViewState('?fidelity=1', { fidelity: null }), '');
});
