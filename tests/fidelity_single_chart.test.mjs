// The Fidelity panel as the expanded chart (SingleChartView) drives it:
// closed by default and silent while closed; open, one request with the
// parameters of the query that drew the chart, and one more for each
// settled zoom of the chart, rerun of its query, or switch to the heatmap.
// Renders the real SingleChartView with ViewerApi stubbed.
import { test } from 'node:test';
import assert from 'node:assert/strict';

// The components touch the DOM at import; a vnode-returning `m` and a few
// stubs are enough to render them in node. These globals are safe only
// because `node --test` runs each file in its own process.
const isVnode = (x) => x != null && typeof x === 'object' && 'tag' in x;
globalThis.m = (tag, ...rest) => {
    const attrs = rest.length && rest[0] != null && typeof rest[0] === 'object'
        && !Array.isArray(rest[0]) && !isVnode(rest[0]) ? rest.shift() : {};
    return { tag, attrs, children: rest.length === 1 ? rest[0] : rest };
};
globalThis.m.route = Object.assign(() => {}, { get: () => '/cpu/chart/busy', set() {}, prefix: '#!' });
globalThis.m.redraw = () => {};
globalThis.requestAnimationFrame = () => 0;
globalThis.window = {
    addEventListener() {}, removeEventListener() {}, location: { search: '', hash: '', pathname: '/' },
    history: { replaceState() {} }, matchMedia: () => ({ matches: false, addEventListener() {} }),
};
globalThis.document = {
    documentElement: { dataset: {}, getAttribute() {}, setAttribute() {} },
    addEventListener() {}, body: { appendChild() {} }, getElementById: () => null, querySelector: () => null,
    createElement: () => ({ style: {}, classList: { add() {}, remove() {} }, appendChild() {}, setAttribute() {} }),
    querySelectorAll: () => [],
};
globalThis.getComputedStyle = () => ({ getPropertyValue: () => '' });

const { ViewerApi } = await import('../src/viewer/assets/lib/viewer_api.js');
const { setStepOverride, setDisplayMode } = await import('../src/viewer/assets/lib/data.js');
const { SingleChartView } = await import('../src/viewer/assets/lib/features/explorers.js');
const { FidelityPanel, FidelityRequests, ZOOM_SETTLE_MS } = await import('../src/viewer/assets/lib/features/fidelity_panel.js');

const META = { minTime: 0, maxTime: 60, interval: 1 };
ViewerApi.getMetadata = async () => ({ status: 'success', data: META });
ViewerApi.queryRange = async (query) => {
    if (query.startsWith('histogram_heatmap(')) {
        const result = { timestamps: [1], bucket_bounds: [1, 2], data: [[0, 0, 1]], min_value: 1, max_value: 1 };
        return { status: 'success', data: { resultType: 'histogram_heatmap', result } };
    }
    return { status: 'success', data: { resultType: 'matrix', result: [{ metric: {}, values: [[1, '1']] }] } };
};
ViewerApi.queryRangeDisplay = async () => { throw new Error('no display transport'); };

// Each fidelity request, as sent.
const asked = [];
let answer = async () => ({ status: 'success', data: null });
ViewerApi.getFidelity = async (query, start, end, step, opts) => {
    asked.push({
        query, start, end, step, points: opts.points, rateMode: opts.rateMode, scope: opts.scope,
        drawnStart: opts.drawnStart, drawnEnd: opts.drawnEnd,
    });
    return answer();
};

const flush = () => new Promise((r) => setTimeout(r, 0));
const settle = () => new Promise((r) => setTimeout(r, ZOOM_SETTLE_MS + 50));

const walk = (node, out = []) => {
    if (node == null || typeof node !== 'object') return out;
    if (Array.isArray(node)) { node.forEach((n) => walk(n, out)); return out; }
    out.push(node);
    walk(node.children, out);
    return out;
};

// A mounted view of chart `busy`, with the link's query string `search`.
const mount = (search, plotOverrides = {}) => {
    window.location.search = search;
    const plot = {
        promql_query: 'sum(irate(cpu_usage[5m]))',
        opts: { id: 'busy', title: 'Busy', type: 'line' },
        ...plotOverrides,
    };
    const vnode = {
        attrs: {
            data: { groups: [{ subgroups: [{ plots: [plot] }] }], interval: 1 },
            chartId: 'busy',
            sectionRoute: '/cpu',
            applyResultToPlot: () => {},
        },
        state: {},
    };
    SingleChartView.oninit(vnode);
    // One redraw: the view, then the panel's own view, as mithril draws it.
    const draw = () => {
        const tree = SingleChartView.view(vnode);
        const node = walk(tree).find((n) => n.tag === FidelityPanel);
        return { tree, node, panel: node && FidelityPanel.view({ attrs: node.attrs }) };
    };
    const action = (label) => walk(draw().tree).find((n) => n.tag === 'button.section-action-btn' && n.children === label);
    return { vnode, draw, action, state: vnode.state };
};

const reset = () => {
    asked.length = 0;
    answer = async () => ({ status: 'success', data: null });
    setStepOverride(null);
    setDisplayMode(false);
};

test('the panel is closed by default and sends nothing while closed', async () => {
    reset();
    const v = mount('');
    await flush(); // the metadata
    for (let i = 0; i < 5; i++) {
        const { node, panel } = v.draw();
        assert.equal(node.attrs.open, false);
        assert.equal(panel.tag, 'section.fidelity-panel.closed');
    }
    // A zoom while closed sends nothing either.
    v.state.singleChartsState.setZoom({ startValue: 10_000, endValue: 20_000 }, { source: 'local' });
    await settle();
    v.draw();
    await flush();
    assert.equal(asked.length, 0);

    // Opened: one request, for the window the zoom shows.
    v.draw().node.attrs.onToggle(true);
    for (let i = 0; i < 3; i++) v.draw();
    await flush();
    assert.equal(asked.length, 1);
    assert.deepEqual([asked[0].start, asked[0].end], [10, 20]);
});

test('open, one request with the chart\'s parameters, and one per settled zoom', async () => {
    reset();
    const v = mount('?fidelity=1');
    // Until the metadata is in: measuring, nothing sent.
    const first = JSON.stringify(v.draw().panel);
    assert.match(first, /Measuring…/);
    assert.doesNotMatch(first, /no query to measure/);
    await flush();
    for (let i = 0; i < 3; i++) v.draw();
    await flush();
    assert.equal(asked.length, 1);
    assert.deepEqual(asked[0], {
        query: 'sum(irate(cpu_usage[5m]))', start: 0, end: 60, step: 1, points: null,
        rateMode: 'grid', scope: null, drawnStart: null, drawnEnd: null,
    });

    // Three zooms in quick succession: one request, for the last, once it
    // has settled.
    const zoom = (startValue, endValue) => v.state.singleChartsState.setZoom({ startValue, endValue }, { source: 'local' });
    zoom(5_000, 50_000);
    v.draw();
    zoom(10_000, 40_000);
    v.draw();
    zoom(20_000, 35_000);
    v.draw();
    await flush();
    assert.equal(asked.length, 1, 'nothing before the zoom settles');
    await settle();
    v.draw();
    v.draw();
    await flush();
    assert.equal(asked.length, 2);
    assert.deepEqual(
        [asked[1].start, asked[1].end, asked[1].drawnStart, asked[1].drawnEnd],
        [20, 35, 0, 60],
    );

    // A zoom given in percent of the drawn range.
    v.state.singleChartsState.setZoom({ start: 50, end: 75 }, { source: 'local' });
    await settle();
    v.draw();
    await flush();
    assert.equal(asked.length, 3);
    assert.deepEqual([asked[2].start, asked[2].end], [30, 45]);

    // Reset: the whole chart again.
    v.state.singleChartsState.setZoom(null, { source: 'local' });
    await settle();
    v.draw();
    await flush();
    assert.equal(asked.length, 4);
    assert.deepEqual([asked[3].start, asked[3].end, asked[3].drawnStart], [0, 60, null]);
});

test('a display chart keeps its budget and drawn range when zoomed', async () => {
    reset();
    setDisplayMode(true);
    const v = mount('?fidelity=1');
    await flush();
    v.draw();
    await flush();
    assert.equal(asked.length, 1);
    assert.ok(asked[0].points > 0);
    v.state.singleChartsState.setZoom({ startValue: 10_000, endValue: 20_000 }, { source: 'local' });
    await settle();
    v.draw();
    await flush();
    assert.equal(asked.length, 2);
    assert.equal(asked[1].points, asked[0].points);
    assert.deepEqual([asked[1].drawnStart, asked[1].drawnEnd], [0, 60]);
    reset();
});

test('a query the view runs itself is what the panel measures', async () => {
    reset();
    const v = mount('?fidelity=1');
    await flush();
    v.draw();
    await flush();
    assert.equal(asked.length, 1);

    // Edited and executed: a plain range query of the edited text.
    v.state.query = 'sum(irate(cpu_usage[1m]))';
    const execute = walk(v.draw().tree).find((n) => n.tag === 'button.execute-btn');
    await execute.attrs.onclick();
    v.draw();
    await flush();
    assert.equal(asked.length, 2);
    assert.equal(asked[1].query, 'sum(irate(cpu_usage[1m]))');
    assert.equal(asked[1].rateMode, 'grid');

    // SHOW SAMPLES: the same in raw mode.
    await v.action('SHOW SAMPLES').attrs.onclick();
    await flush();
    v.draw();
    await flush();
    assert.equal(asked.length, 3);
    assert.equal(asked[2].rateMode, 'raw');
});

const histogram = {
    promql_query: 'ttft',
    opts: { id: 'busy', title: 'TTFT', type: 'histogram', subtype: 'percentiles', percentiles: [0.5, 0.95] },
};

test('a histogram chart is measured with its quantile query, then its heatmap', async () => {
    reset();
    const v = mount('?fidelity=1', histogram);
    await flush();
    v.draw();
    await flush();
    assert.equal(asked.length, 1);
    assert.match(asked[0].query, /^histogram_quantiles\(\[0\.5, 0\.95\], ttft/);

    await v.action('SHOW HEATMAP').attrs.onclick();
    v.draw();
    await flush();
    assert.equal(asked.length, 2);
    assert.equal(asked[1].query, 'histogram_heatmap(ttft)');
    assert.equal(asked[1].step, 1);

    // Back to the quantiles: their query again.
    await v.action('SHOW PERCENTILES').attrs.onclick();
    v.draw();
    await flush();
    assert.equal(asked.length, 3);
    assert.equal(asked[2].query, asked[0].query);
});

test('a strided heatmap is measured at its stride', async () => {
    reset();
    setStepOverride(10);
    const v = mount('?fidelity=1', histogram);
    await flush();
    await v.action('SHOW HEATMAP').attrs.onclick();
    v.draw();
    await flush();
    const last = asked[asked.length - 1];
    assert.equal(last.query, 'histogram_heatmap(ttft, 10)');
    assert.equal(last.step, 10);
    reset();
});

test('a failed request is sent again when the panel is closed and opened', async () => {
    reset();
    answer = async () => ({ status: 'error', error: 'busy' });
    const v = mount('?fidelity=1');
    await flush();
    v.draw();
    await flush();
    assert.match(JSON.stringify(v.draw().panel), /Fidelity could not be measured: busy/);
    // Redrawn open, it does not ask again.
    v.draw();
    await flush();
    assert.equal(asked.length, 1);
    answer = async () => ({ status: 'success', data: null });
    v.draw().node.attrs.onToggle(false);
    v.draw();
    v.draw().node.attrs.onToggle(true);
    v.draw();
    await flush();
    assert.equal(asked.length, 2);
});

test('an answer to an older request is dropped', async () => {
    // The first request answers after the second: its answer, or its
    // failure, must not replace the second's.
    for (const late of [
        (release) => release({ status: 'success', data: { which: 'old' } }),
        (release, fail) => fail(new Error('old failed')),
    ]) {
        const pending = [];
        const requests = new FidelityRequests((params) => new Promise((resolve, reject) => {
            pending.push({ params, resolve, reject });
        }));
        requests.update(true, { query: 'a' });
        requests.update(true, { query: 'b' });
        await flush();
        assert.equal(pending.length, 2);
        pending[1].resolve({ status: 'success', data: { which: 'new' } });
        await flush();
        late(pending[0].resolve, pending[0].reject);
        await flush();
        await flush();
        assert.equal(requests.status, 'ok');
        assert.deepEqual(requests.data, { which: 'new' });
    }
});

// The spec the view hands its chart.
const chartSpec = (v) => walk(v.draw().tree).find((n) => n.attrs?.chartsState && n.attrs?.spec)?.attrs.spec;

test('after SHOW SAMPLES, a zoom sends one request for the zoomed window', async () => {
    reset();
    const v = mount('?fidelity=1');
    await flush();
    v.draw();
    await flush();
    await v.action('SHOW SAMPLES').attrs.onclick();
    await flush();
    v.draw();
    await flush();
    assert.equal(asked.length, 2);
    assert.equal(asked[1].rateMode, 'raw');
    // The rerun drew the chart afresh: a zoom of the new chart is watched.
    v.state.singleChartsState.setZoom({ startValue: 10_000, endValue: 20_000 }, { source: 'local' });
    await settle();
    v.draw();
    v.draw();
    await flush();
    assert.equal(asked.length, 3);
    assert.deepEqual(
        [asked[2].start, asked[2].end, asked[2].rateMode, asked[2].drawnStart, asked[2].drawnEnd],
        [10, 20, 'raw', 0, 60],
    );
});

test('after a heatmap switch, a zoom sends one request for the zoomed window', async () => {
    reset();
    const v = mount('?fidelity=1', histogram);
    await flush();
    v.draw();
    await flush();
    await v.action('SHOW HEATMAP').attrs.onclick();
    v.draw();
    await flush();
    assert.equal(asked.length, 2);
    v.state.singleChartsState.setZoom({ startValue: 15_000, endValue: 30_000 }, { source: 'local' });
    await settle();
    v.draw();
    v.draw();
    await flush();
    assert.equal(asked.length, 3);
    assert.equal(asked[2].query, 'histogram_heatmap(ttft)');
    assert.deepEqual([asked[2].start, asked[2].end], [15, 30]);
});

test('a zoom before an Execute does not survive it', async () => {
    reset();
    const v = mount('?fidelity=1');
    await flush();
    v.draw();
    await flush();
    v.state.singleChartsState.setZoom({ startValue: 10_000, endValue: 20_000 }, { source: 'local' });
    await settle();
    v.draw();
    await flush();
    assert.equal(asked.length, 2);
    // The rerun draws the whole range again: so is the request.
    v.state.query = 'sum(irate(cpu_usage[1m]))';
    await walk(v.draw().tree).find((n) => n.tag === 'button.execute-btn').attrs.onclick();
    v.draw();
    await flush();
    assert.equal(asked.length, 3);
    assert.deepEqual([asked[2].start, asked[2].end, asked[2].drawnStart], [0, 60, null]);
});

test('unmounting clears a zoom still settling', async () => {
    reset();
    const v = mount('?fidelity=1');
    await flush();
    v.draw();
    await flush();
    const cleared = [];
    const clear = globalThis.clearTimeout;
    globalThis.clearTimeout = (id) => { cleared.push(id); return clear(id); };
    try {
        v.state.singleChartsState.setZoom({ startValue: 10_000, endValue: 20_000 }, { source: 'local' });
        const timer = v.state.zoomTimer;
        assert.ok(timer != null);
        cleared.length = 0;
        SingleChartView.onremove(v.vnode);
        assert.ok(cleared.includes(timer), 'the settle timer is cleared');
    } finally {
        globalThis.clearTimeout = clear;
    }
    await settle();
    assert.equal(v.state.zoom, null);
    assert.equal(asked.length, 1);
});

test('the chart\'s axis spans the range its query was run over', async () => {
    reset();
    const v = mount('?fidelity=1');
    await flush();
    assert.deepEqual(chartSpec(v).time_range, [0, 60]);
    // SHOW SAMPLES, and a query typed into the view.
    await v.action('SHOW SAMPLES').attrs.onclick();
    await flush();
    assert.deepEqual(chartSpec(v).time_range, [0, 60]);
    v.state.query = 'sum(irate(cpu_usage[1m]))';
    await walk(v.draw().tree).find((n) => n.tag === 'button.execute-btn').attrs.onclick();
    assert.deepEqual(chartSpec(v).time_range, [0, 60]);
    // The heatmap of a histogram chart.
    const h = mount('?fidelity=1', histogram);
    await flush();
    assert.deepEqual(chartSpec(h).time_range, [0, 60]);
    await h.action('SHOW HEATMAP').attrs.onclick();
    assert.equal(chartSpec(h).opts.style, 'histogram_heatmap');
    assert.deepEqual(chartSpec(h).time_range, [0, 60]);
});

test('a per-entity heatmap\'s time axis is pinned to the queried range, and a zoom is of that range', async () => {
    reset();
    const v = mount('?fidelity=1', {
        opts: { id: 'busy', title: 'Busy', type: 'line', style: 'heatmap' },
        time_data: [10, 11, 12, 50],
        data: [[0, 0, 1]],
    });
    await flush();
    assert.deepStrictEqual(chartSpec(v).time_range, [0, 60]);
    v.draw();
    await flush();
    assert.equal(asked.length, 1);
    assert.deepEqual([asked[0].start, asked[0].end, asked[0].drawnStart, asked[0].drawnEnd], [0, 60, null, null]);
    // A zoom in percent is of the pinned axis, the queried range.
    v.state.singleChartsState.setZoom({ start: 50, end: 100 }, { source: 'local' });
    await settle();
    v.draw();
    await flush();
    assert.deepEqual([asked[1].start, asked[1].end, asked[1].drawnStart, asked[1].drawnEnd], [30, 60, 0, 60]);
});

test('a resize after the chart was fetched changes nothing in the panel and sends nothing', async () => {
    reset();
    setDisplayMode(true);
    // What the section's fetch recorded on the plot (data.js plot.fetched).
    const fetched = { start: 0, end: 60, step: 1, points: 300, drawnStart: 0, drawnEnd: 60 };
    try {
        globalThis.window.innerWidth = 2400;
        const v = mount('?fidelity=1', { fetched });
        await flush();
        v.draw();
        await flush();
        assert.equal(asked.length, 1);
        assert.equal(asked[0].points, 300);
        globalThis.window.innerWidth = 700;
        for (let i = 0; i < 3; i++) v.draw();
        await flush();
        assert.equal(asked.length, 1);
    } finally {
        delete globalThis.window.innerWidth;
        reset();
    }
});
