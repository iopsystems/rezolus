// The expanded chart's Fidelity panel (features/fidelity_panel.js): closed,
// it sends nothing; open, it sends one request with the parameters of the
// chart's own query (data.js chartQueryParams, checked against what
// processDashboardData sends), and one more for each change of them; the
// zoom of the expanded chart (zoomedParams; driven through SingleChartView
// in fidelity_single_chart.test.mjs). And the words it uses for each reason.
import { test } from 'node:test';
import assert from 'node:assert';
import {
    createDataApi, setDisplayMode, setStepOverride, setRangeOverride, clearDisplayTiles,
} from '../src/viewer/assets/lib/data.js';
import { ViewerApi } from '../src/viewer/assets/lib/viewer_api.js';
import {
    FidelityPanel, FidelityRequests, fidelityText, reasonText, unknownText, formatSpan, formatInstant,
    zoomedParams,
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
const recorder = (metadata = meta) => {
    const calls = { range: [], display: [], fidelity: [] };
    const api = createDataApi({
        getMetadata: async () => ({ status: 'success', data: metadata }),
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

// A display response as crates/dashboard/src/display_wire.rs encodes it:
// [u32 LE headerLen][JSON header][pad to 8B][six f64 LE columns per series].
// Unless a series says `decimated`, the page's tile cache serves any window
// inside it.
const displayBody = (series) => {
    const header = new TextEncoder().encode(JSON.stringify({
        resultType: 'matrix',
        budget: 100,
        series: series.map(({ metric, t, decimated }) => ({ metric, n: t.length, decimated })),
    }));
    const start = Math.ceil((4 + header.length) / 8) * 8;
    const n = series.reduce((acc, x) => acc + 6 * x.t.length, 0);
    const buf = new ArrayBuffer(start + n * 8);
    new DataView(buf).setUint32(0, header.length, true);
    new Uint8Array(buf, 4).set(header);
    const out = new Float64Array(buf, start);
    let i = 0;
    for (const { t } of series) {
        for (let c = 0; c < 6; c++) for (const v of t) out[i++] = c === 0 ? v : 1;
    }
    return buf;
};

// The width the page measures a chart's budget from: with no chart cell,
// half the window (data.js `pixelBudget`), so a budget of a quarter of
// that, between 75 and 300.
const setWindowWidth = (px) => { globalThis.window = { innerWidth: px }; };
const BUDGET_AT = (px) => Math.round(Math.max(300, Math.min(1200, px / 2)) / 4);

// Display responses recorded and answered with `body`; restore() puts the
// transport back.
const displayStub = (calls, body = () => displayBody([{ metric: {}, t: [1000, 1300] }])) => {
    const original = ViewerApi.queryRangeDisplay;
    ViewerApi.queryRangeDisplay = async (query, start, end, step, opts) => {
        calls.display.push({ query, start, end, step, points: opts.points, scope: opts.scope });
        const buf = body(query);
        return buf ? { buffer: buf } : { json: { status: 'error', error: 'not here' } };
    };
    return () => { ViewerApi.queryRangeDisplay = original; };
};

const percentilePlot = () => ({
    promql_query: 'histogram_quantiles([0.5, 0.99], latency)',
    opts: { id: 'p1', type: 'histogram', subtype: 'percentiles', title: 'Latency' },
});

for (const [name, mkPlot] of [['line', linePlot], ['quantile', percentilePlot]]) {
    test(`a ${name} chart drawn by a display query is measured with the budget it was fetched with`, async () => {
        reset();
        setDisplayMode(true);
        const { api, calls } = recorder();
        const restore = displayStub(calls);
        try {
            setWindowWidth(1400);
            const plot = mkPlot();
            await api.processDashboardData(section([plot]), null, '/cpu');
            assert.strictEqual(calls.display.length, 1);
            const sent = calls.display[0];
            assert.strictEqual(sent.points, BUDGET_AT(1400));
            // The window is resized before the panel asks: the chart was
            // drawn with the first budget, and is measured with it.
            setWindowWidth(800);
            const queries = api.buildEffectiveQueries(plot, { sectionRoute: '/cpu' });
            const params = api.chartQueryParams(plot, queries, meta);
            assert.deepStrictEqual(params, {
                ...sent, scope: plot.scope ?? null, rateMode: 'grid', drawnStart: 1000, drawnEnd: 1600,
            });
            assert.notStrictEqual(BUDGET_AT(800), sent.points);
        } finally {
            restore();
            delete globalThis.window;
            reset();
        }
    });
}

test('a display fetch that fell back to the plain matrix is measured as one', async () => {
    reset();
    setDisplayMode(true);
    const { api, calls } = recorder();
    const restore = displayStub(calls, () => null);
    try {
        const plot = linePlot();
        await api.processDashboardData(section([plot]), null, '/cpu');
        assert.strictEqual(calls.display.length, 1);
        assert.strictEqual(calls.range.length, 1);
        const params = api.chartQueryParams(plot, api.buildEffectiveQueries(plot, { sectionRoute: '/cpu' }), meta);
        assert.deepStrictEqual(params, { ...calls.range[0], points: null });
    } finally {
        restore();
        reset();
    }
});

test('a chart drawn from a cached tile is measured with the tile\'s budget and range', async () => {
    reset();
    setDisplayMode(true);
    const { api, calls } = recorder();
    const restore = displayStub(calls);
    try {
        setWindowWidth(1400);
        await api.processDashboardData(section([linePlot()]), null, '/cpu');
        assert.strictEqual(calls.display.length, 1);
        const first = calls.display[0];
        // A narrower window and another layout: served from the tile.
        setWindowWidth(800);
        setRangeOverride({ start: 1100, end: 1200 });
        const plot = linePlot();
        await api.processDashboardData(section([plot]), null, '/cpu');
        assert.strictEqual(calls.display.length, 1, 'served from the tile');
        const params = api.chartQueryParams(plot, api.buildEffectiveQueries(plot, { sectionRoute: '/cpu' }), meta);
        assert.deepStrictEqual(params, {
            query: first.query, start: 1100, end: 1200, step: first.step, points: first.points,
            drawnStart: 1000, drawnEnd: 1600, rateMode: 'grid', scope: ['u1'],
        });
        // A zoom of it keeps the tile's range as the drawn one.
        const zoomed = zoomedParams(params, { startValue: 1_150_000, endValue: 1_200_000 });
        assert.deepStrictEqual([zoomed.start, zoomed.drawnStart, zoomed.drawnEnd], [1150, 1000, 1600]);
    } finally {
        restore();
        delete globalThis.window;
        reset();
    }
});

test('a chart is measured with the cached tile that served it, not another of its query', async () => {
    reset();
    setDisplayMode(true);
    const { api, calls } = recorder();
    // The first tile spans the whole recording and is decimated, so it is too
    // coarse for the narrower windows; the second is not.
    const bodies = [
        displayBody([{ metric: {}, t: [1000, 1300, 1600], decimated: true }]),
        displayBody([{ metric: {}, t: [1100, 1200, 1300] }]),
    ];
    const restore = displayStub(calls, () => bodies[calls.display.length - 1]);
    try {
        setWindowWidth(1400);
        await api.processDashboardData(section([linePlot()]), null, '/cpu');
        setWindowWidth(800);
        setRangeOverride({ start: 1100, end: 1300 });
        await api.processDashboardData(section([linePlot()]), null, '/cpu');
        assert.strictEqual(calls.display.length, 2, 'the first tile is too coarse');
        setRangeOverride({ start: 1150, end: 1250 });
        const plot = linePlot();
        await api.processDashboardData(section([plot]), null, '/cpu');
        assert.strictEqual(calls.display.length, 2, 'served from the second tile');
        const params = api.chartQueryParams(plot, api.buildEffectiveQueries(plot, { sectionRoute: '/cpu' }), meta);
        assert.notStrictEqual(calls.display[0].points, calls.display[1].points);
        assert.strictEqual(params.points, calls.display[1].points);
        assert.deepStrictEqual([params.drawnStart, params.drawnEnd], [1100, 1300]);
    } finally {
        restore();
        delete globalThis.window;
        reset();
    }
});

test('a per-entity rate heatmap is measured at the step it was fetched with', async () => {
    reset();
    setDisplayMode(true);
    // Long enough for the display bucket to be coarser than the native step.
    const long = { minTime: 1000, maxTime: 101000, interval: 1 };
    const { api, calls } = recorder(long);
    try {
        setWindowWidth(1400);
        const plot = {
            promql_query: 'sum by (id) (irate(cpu_usage[5m]))',
            opts: { id: 'c2', type: 'line', title: 'CPU per core' },
        };
        await api.processDashboardData(section([plot]), null, '/cpu');
        assert.strictEqual(calls.range.length, 1);
        const sent = calls.range[0];
        assert.ok(sent.step > 1, `${sent.step}`);
        // Measured at the step the columns were fetched at, after a resize
        // that would give another.
        setWindowWidth(700);
        const params = api.chartQueryParams(plot, api.buildEffectiveQueries(plot, { sectionRoute: '/cpu' }), long);
        assert.deepStrictEqual(params, { ...sent, points: null });
    } finally {
        delete globalThis.window;
        reset();
    }
});

test('a per-entity gauge heatmap is measured with the budget it was fetched with', async () => {
    reset();
    setDisplayMode(true);
    const { api, calls } = recorder();
    const restore = displayStub(calls, () => displayBody([
        { metric: { id: '0' }, t: [1000, 1300] }, { metric: { id: '1' }, t: [1000, 1300] },
    ]));
    try {
        setWindowWidth(1400);
        const plot = {
            promql_query: 'sum by (id) (cpu_frequency)',
            opts: { id: 'c3', type: 'gauge', title: 'Frequency per core' },
        };
        await api.processDashboardData(section([plot]), null, '/cpu');
        assert.strictEqual(calls.display.length, 1);
        const sent = calls.display[0];
        setWindowWidth(700);
        const params = api.chartQueryParams(plot, api.buildEffectiveQueries(plot, { sectionRoute: '/cpu' }), meta);
        assert.deepStrictEqual(params, {
            ...sent, scope: null, rateMode: 'grid', drawnStart: 1000, drawnEnd: 1600,
        });
    } finally {
        restore();
        delete globalThis.window;
        reset();
    }
});

test('a zoom narrows the range and keeps the drawn one', () => {
    const params = { query: 'x', start: 100, end: 700, step: 1, points: 200, rateMode: 'grid', scope: null };
    assert.strictEqual(zoomedParams(params, null), params);
    assert.strictEqual(zoomedParams(params, { start: 0, end: 100 }), params);
    assert.deepStrictEqual(zoomedParams(params, { startValue: 200_000, endValue: 300_000 }),
        { ...params, start: 200, end: 300, drawnStart: 100, drawnEnd: 700 });
    assert.deepStrictEqual(zoomedParams(params, { start: 50, end: 100 }),
        { ...params, start: 400, end: 700, drawnStart: 100, drawnEnd: 700 });
    // Clipped to the drawn range.
    assert.deepStrictEqual(zoomedParams(params, { startValue: 0, endValue: 200_000 }),
        { ...params, start: 100, end: 200, drawnStart: 100, drawnEnd: 700 });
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
        'Read every 1m, drawn every 1.8s: about one point in 33 is at a sample of drive_temp, '
            + 'and the others fall between two.',
    );
    assert.strictEqual(
        reasonText({ reason: 'coarse', selector: 'x', median_interval: 2, plotted_step: 1 }),
        'Read every 2s, drawn every 1s: about one point in 2 is at a sample of x, and the others fall between two.',
    );
    assert.strictEqual(
        reasonText({ reason: 'few_samples', selector: 'x', kind: 'gauge', samples: 0 }),
        'No sample of x in view: anything drawn comes from samples outside it.',
    );
    assert.strictEqual(reasonText({ reason: 'few_samples', selector: 'x', kind: 'gauge', samples: 1 }), 'Only one sample of x in view.');
    // A counter's or histogram's count is of its read's points, not its
    // rows: no number.
    for (const kind of ['counter', 'histogram']) {
        for (const samples of [0, 1]) {
            assert.strictEqual(
                reasonText({ reason: 'few_samples', selector: 'x', kind, samples }),
                'Too few samples of x in view to draw a line.',
            );
        }
    }
    assert.strictEqual(
        reasonText({ reason: 'missing_before', selector: 'ttft', first: 1700000182 }),
        `No sample of ttft before ${formatInstant(1700000182)}.`,
    );
    assert.strictEqual(
        reasonText({ reason: 'missing_before', selector: 'g', kind: 'gauge', first: 1700000182 }),
        `No sample of g before ${formatInstant(1700000182)}.`,
    );
    // A counter's or a histogram's first sample is estimated from its
    // read's first point.
    for (const kind of ['counter', 'histogram']) {
        assert.strictEqual(
            reasonText({ reason: 'missing_before', selector: 'ttft', kind, first: 1700000182 }),
            `The samples of ttft start at about ${formatInstant(1700000182)}.`,
        );
    }
    // The read stopped short of the recording's start: only the stretch
    // from the view's start is known to be empty.
    assert.strictEqual(
        reasonText({ reason: 'missing_before', selector: 'g', kind: 'gauge', first: 1700012660, from: 1700010800 }),
        `No sample of g between ${formatInstant(1700010800)} and ${formatInstant(1700012660)}.`,
    );
    assert.strictEqual(
        reasonText({ reason: 'missing_before', selector: 'c', kind: 'counter', first: 1700012660, from: 1700010800 }),
        `No sample of c between ${formatInstant(1700010800)} and about ${formatInstant(1700012660)}.`,
    );
    assert.strictEqual(
        reasonText({ reason: 'missing_after', selector: 'ttft', last: 1700000030 }),
        `No sample of ttft after ${formatInstant(1700000030)}.`,
    );
    assert.strictEqual(
        reasonText({ reason: 'missing_after', selector: 'g', kind: 'gauge', last: 1700003599, to: 1700005400 }),
        `No sample of g between ${formatInstant(1700003599)} and ${formatInstant(1700005400)}.`,
    );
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
        'x is read at irregular times: 95% of its intervals, gaps aside, are within 700ms of 1s.',
    );
});

test('an unknown verdict says why', () => {
    assert.strictEqual(unknownText({ selector: 'occ', kind: 'gauge_histogram', measured: false }),
        'occ is a gauge histogram, whose sample times cannot be read.');
    assert.strictEqual(unknownText({ selector: 'a|b', kind: 'pattern', measured: false }),
        'a|b is a pattern on the metric name, which cannot be resolved to the metrics it matches.');
    assert.strictEqual(unknownText({ selector: 'gone', kind: 'absent', measured: false }),
        'The recording holds no metric named gone.');
    assert.strictEqual(unknownText({ selector: 'rare', kind: 'gauge', measured: true, samples: 0 }),
        'No sample of rare in or near the view to measure an interval from.');
    for (const kind of ['counter', 'histogram']) {
        assert.strictEqual(unknownText({ selector: 'rare', kind, measured: true, samples: 0 }),
            'Too few samples of rare in or near the view to measure an interval.');
    }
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

    // Degraded with an unknown selector and an absent name beside it: each
    // says why.
    const occ = { metric: 'occ', selector: 'occ', kind: 'gauge_histogram', measured: false, samples: 0, gaps: [] };
    const gone = { metric: 'gone', selector: 'gone', kind: 'absent', measured: false, samples: 0, gaps: [] };
    const mixed = fidelityText({
        ...f, metrics: [...f.metrics, occ, gone], unknown: ['occ'], absent: ['gone'],
    });
    assert.deepStrictEqual(mixed.reasons, [
        'slow_g misses samples in 1 place the chart can show.',
        'occ is a gauge histogram, whose sample times cannot be read.',
        'The recording holds no metric named gone, so it draws nothing; the other selectors are judged.',
    ]);
    // A late start and an early stop are listed with the gaps.
    const late = fidelityText({
        ...f,
        metrics: [{
            ...f.metrics[0], gaps: [],
            missing_before: { start: 1000, end: 1182, interval: 182 },
            missing_after: { start: 1300, end: 1323, interval: 23 },
        }],
    });
    assert.match(late.rows[0].gaps[0], /\(none before\)$/);
    assert.match(late.rows[0].gaps[1], /\(none after\)$/);
    // A counter's start is estimated; a stretch the read stopped inside
    // says that beyond it is unknown.
    const cut = fidelityText({
        ...f,
        metrics: [{
            ...f.metrics[0], kind: 'counter', gaps: [],
            missing_before: { start: 1000, end: 1182, interval: 182, cut: true },
            missing_after: { start: 1300, end: 1323, interval: 23, cut: true },
        }],
    });
    assert.match(cut.rows[0].gaps[0], /\(none in this stretch; before it, unknown; start estimated\)$/);
    assert.match(cut.rows[0].gaps[1], /\(none in this stretch; after it, unknown\)$/);
    const est = fidelityText({
        ...f,
        metrics: [{
            ...f.metrics[0], kind: 'histogram', gaps: [],
            missing_before: { start: 1000, end: 1182, interval: 182 },
        }],
    });
    assert.match(est.rows[0].gaps[0], /\(none before; start estimated\)$/);
    // A histogram drawn per row, or per stride window, says so.
    const perRow = fidelityText({ ...f, evaluated_at: null, per_row: 'lat' });
    assert.deepStrictEqual(perRow.summary.find(([k]) => k === 'Drawn at'),
        ['Drawn at', 'each row of lat that holds observations, whatever the step']);
    const strided = fidelityText({ ...f, evaluated_at: null, stride: 4 });
    assert.deepStrictEqual(strided.summary.find(([k]) => k === 'Drawn at'),
        ['Drawn at', 'one point per 4s window (the stride), whatever the step']);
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

test('a per-entity gauge heatmap served from a cached tile keeps the tile\'s column width', async () => {
    reset();
    setDisplayMode(true);
    const { api, calls } = recorder();
    const restore = displayStub(calls, () => displayBody([
        { metric: { id: '0' }, t: [1000, 1101, 1199, 1300] },
        { metric: { id: '1' }, t: [1000, 1101, 1199, 1300] },
    ]));
    const gauge = () => ({
        promql_query: 'sum by (id) (cpu_frequency)',
        opts: { id: 'c3', type: 'gauge', title: 'Frequency per core' },
    });
    try {
        // Fetched over 600 s with 300 buckets: 2 s columns.
        setWindowWidth(2400);
        await api.processDashboardData(section([gauge()]), null, '/cpu');
        assert.strictEqual(calls.display[0].points, 300);
        // A 100 s window at another budget would have 1 s columns; the
        // tile's are 2 s wide.
        setWindowWidth(1000);
        setRangeOverride({ start: 1100, end: 1200 });
        const plot = gauge();
        await api.processDashboardData(section([plot]), null, '/cpu');
        assert.strictEqual(calls.display.length, 1, 'served from the tile');
        assert.deepStrictEqual(plot.time_data, [1100, 1198]);
    } finally {
        restore();
        delete globalThis.window;
        reset();
    }
});

test('a chart drawn per histogram row is drawn at most every row interval', () => {
    const f = {
        step: 1, plotted_step: 1, statistic: 'point', evaluations_per_point: 1,
        evaluated_at: null, coarsest: 'lat', samples_per_point: 1, per_row: 'lat', stride: null,
        metrics: [{
            metric: 'lat', selector: 'lat', kind: 'histogram', measured: true, samples: 60,
            first: 0, last: 60, median_interval: 1, min_interval: 1, max_interval: 1, jitter: 0, gaps: [],
        }],
        verdict: 'faithful', degraded: [], unknown: [],
    };
    const t = fidelityText(f);
    assert.deepStrictEqual(t.summary[1], ['Points drawn at most every', '1s']);
    assert.deepStrictEqual(t.summary.find(([k]) => k === 'Drawn at'),
        ['Drawn at', 'each row of lat that holds observations, whatever the step']);
    assert.deepStrictEqual(fidelityText({ ...f, per_row: null }).summary[1], ['Points drawn every', '1s']);
});
