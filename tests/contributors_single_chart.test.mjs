// The Top cgroups panel as the expanded chart (SingleChartView) drives it:
// offered on a chart of a paired host counter once the baseline's metric
// catalog lists the per-cgroup metric (one recording, a comparison), or a
// probe finds the chart's recording's per-cgroup series (a combined view), closed unless the link says `contributors=1`, the two
// table queries sent at the end of the range in view with the chart's
// scope, the recording named in a combined view and a comparison, and
// nothing on any other chart. Renders the real SingleChartView with
// ViewerApi stubbed.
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
const urls = [];
globalThis.window = {
    addEventListener() {}, removeEventListener() {}, location: { search: '', hash: '', pathname: '/' },
    history: {
        replaceState(_s, _t, url) {
            urls.push(url);
            window.location.search = url.slice(url.indexOf('?') >= 0 ? url.indexOf('?') : url.length);
        },
    },
    matchMedia: () => ({ matches: false, addEventListener() {} }),
};
globalThis.document = {
    documentElement: { dataset: {}, getAttribute() {}, setAttribute() {} },
    addEventListener() {}, body: { appendChild() {} }, getElementById: () => null, querySelector: () => null,
    createElement: () => ({ style: {}, classList: { add() {}, remove() {} }, appendChild() {}, setAttribute() {} }),
    querySelectorAll: () => [],
};
globalThis.getComputedStyle = () => ({ getPropertyValue: () => '' });

const { ViewerApi } = await import('../src/viewer/assets/lib/viewer_api.js');
const { SingleChartView } = await import('../src/viewer/assets/lib/features/explorers.js');
const { ContributorPanel, PROBE_RETRY_MS } = await import('../src/viewer/assets/lib/features/cgroup_contributors.js');
const { ZOOM_SETTLE_MS } = await import('../src/viewer/assets/lib/features/fidelity_panel.js');

const META = { minTime: 0, maxTime: 60, interval: 1 };
ViewerApi.getMetadata = async () => ({ status: 'success', data: META });
ViewerApi.getFidelity = async () => ({ status: 'success', data: null });
ViewerApi.queryRangeDisplay = async () => { throw new Error('no display transport'); };

// The catalog as asked (by capture); it lists cgroup_cpu_usage with
// `cgroupSeries` series, and fails while `catalogFails`.
const catalogAsks = [];
let catalogFails = false;
ViewerApi.getMetrics = async (source, captureId) => {
    catalogAsks.push(captureId);
    if (catalogFails) throw new Error('catalog down');
    return {
        source: 'rezolus',
        metrics: [
            { name: 'cpu_usage', metric_type: 'counter', series_count: 2 },
            { name: 'cgroup_cpu_usage', metric_type: 'counter', series_count: cgroupSeries },
        ],
    };
};

const matrix = (rows) => ({
    status: 'success',
    data: { resultType: 'matrix', result: rows.map(([metric, v]) => ({ metric, values: [[60, String(v)]] })) },
});

// The panel's queries as sent (the chart's own are answered and not kept);
// `cgroupSeries` is how many per-cgroup series the probe finds; `hold`, when
// set, keeps the table answers back until it resolves; `rangeEmpty` makes
// the cgroups' table query find none.
const asked = [];
let cgroupSeries = 2;
let hold = null;
let rangeEmpty = false;
const isPanelQuery = (q) => q.includes('sum_over_time(increase(');
ViewerApi.queryRange = async (query, start, end, step, captureId, signal, rateMode, scope) => {
    if (!isPanelQuery(query)) {
        if (query.startsWith('histogram_heatmap(')) {
            const result = { timestamps: [1], bucket_bounds: [1, 2], data: [[0, 0, 1]], min_value: 1, max_value: 1 };
            return { status: 'success', data: { resultType: 'histogram_heatmap', result } };
        }
        return { status: 'success', data: { resultType: 'matrix', result: [{ metric: {}, values: [[1, '1']] }] } };
    }
    asked.push({ query, start, end, step, captureId, rateMode, scope });
    if (query.startsWith('count(')) return cgroupSeries ? matrix([[{}, cgroupSeries]]) : matrix([]);
    const range = end; // the answer names the range it was asked for
    if (hold) await hold;
    if (query.startsWith('sum(sum_over_time')) return matrix([[{}, 100e9]]);
    if (rangeEmpty) return matrix([]);
    return matrix([[{ name: `/to${range}`, id: '2' }, 60e9], [{ name: '/b', id: '3' }, 30e9]]);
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
const mount = (search, { plot: plotOverrides = {}, attrs = {} } = {}) => {
    window.location.search = search;
    const plot = {
        promql_query: 'sum(irate(cpu_usage[5m])) / cpu_cores / 1000000000',
        opts: { id: 'busy', title: 'Busy', type: 'line' },
        ...plotOverrides,
    };
    const vnode = {
        attrs: {
            data: { groups: [{ subgroups: [{ plots: [plot] }] }], interval: 1 },
            chartId: 'busy',
            sectionRoute: '/cpu',
            applyResultToPlot: () => {},
            ...attrs,
        },
        state: {},
    };
    SingleChartView.oninit(vnode);
    // One redraw: the view, then the panel's own view, as mithril draws it.
    const draw = () => {
        const tree = SingleChartView.view(vnode);
        const node = walk(tree).find((n) => n.tag === ContributorPanel);
        return { tree, node, panel: node && ContributorPanel.view({ attrs: node.attrs }) };
    };
    return { vnode, draw, state: vnode.state };
};

// Draw until the view settles: the metadata, the probe, the table.
const drawn = async (v, rounds = 3) => {
    let out;
    for (let i = 0; i < rounds; i++) {
        out = v.draw();
        await flush();
    }
    return v.draw();
};

const reset = () => {
    asked.length = 0;
    urls.length = 0;
    cgroupSeries = 2;
    hold = null;
    rangeEmpty = false;
    catalogAsks.length = 0;
    catalogFails = false;
};

const probes = () => asked.filter((a) => a.query.startsWith('count('));
const tables = () => asked.filter((a) => !a.query.startsWith('count('));

test('opened from the link: the catalog, then the two queries at the end of the drawn range', async () => {
    reset();
    const v = mount('?contributors=1');
    const { node, panel } = await drawn(v);
    assert.ok(node, 'the panel is mounted');
    assert.equal(node.attrs.open, true);
    assert.equal(panel.tag, 'section.contributors-panel.open');
    assert.deepEqual(catalogAsks, ['baseline']);
    assert.equal(probes().length, 0, 'one recording: the catalog decides, no probe');
    assert.deepEqual(tables().map((a) => [a.query, a.start, a.end, a.scope]), [
        ['sum(sum_over_time(increase(cpu_usage[100ms])[60000ms:100ms]))', 60, 60, null],
        ['sum by (name, id) (sum_over_time(increase(cgroup_cpu_usage[100ms])[60000ms:100ms]))', 60, 60, null],
    ]);
    const text = JSON.stringify(panel);
    assert.match(text, /\/to60/);
    assert.match(text, /No cgroup accounts for 10 s/);
    assert.match(text, /in the last 100 ms before its last sample/);
    assert.equal(node.attrs.recording, null, 'one recording: no line naming it');
});

test('closed by default: the toggle only, and the link says when it is open', async () => {
    reset();
    const v = mount('');
    let { node, panel } = await drawn(v);
    assert.equal(node.attrs.open, false);
    assert.equal(panel.tag, 'section.contributors-panel.closed');
    assert.equal(probes().length, 0);
    assert.equal(catalogAsks.length, 1);
    assert.equal(tables().length, 0, 'closed, no table query');

    node.attrs.onToggle(true);
    assert.equal(window.location.search, '?contributors=1');
    ({ node, panel } = await drawn(v));
    assert.equal(node.attrs.open, true);
    assert.equal(tables().length, 2);
    assert.equal(probes().length + catalogAsks.length, 1, 'opening does not ask again');

    node.attrs.onToggle(false);
    assert.equal(window.location.search, '');
    ({ node, panel } = await drawn(v));
    assert.equal(panel.tag, 'section.contributors-panel.closed');
    assert.equal(tables().length, 2);
});

test('a zoom reads the range it shows once settled; the catalog is asked once', async () => {
    reset();
    const v = mount('?contributors=1');
    await drawn(v);
    assert.equal(tables().length, 2);
    v.state.singleChartsState.setZoom({ startValue: 10_000, endValue: 40_000 }, { source: 'local' });
    await settle();
    const { panel } = await drawn(v);
    assert.equal(tables().length, 4);
    assert.deepEqual(tables().slice(2).map((a) => [a.end, a.query.match(/\[(\d+ms):/)[1]]), [[40, '30000ms'], [40, '30000ms']]);
    assert.match(JSON.stringify(panel), /\/to40/);
    assert.equal(probes().length, 0);
    assert.equal(catalogAsks.length, 1, 'a zoom does not ask the catalog again');
});

test('an answer that arrives after the zoom changed is not shown', async () => {
    reset();
    let release;
    hold = new Promise((r) => { release = r; });
    const v = mount('?contributors=1');
    await drawn(v);
    assert.equal(tables().length, 2);
    v.state.singleChartsState.setZoom({ startValue: 20_000, endValue: 50_000 }, { source: 'local' });
    await settle();
    await drawn(v);
    assert.equal(tables().length, 4);
    release();
    hold = null;
    await flush();
    await flush();
    const { panel } = await drawn(v);
    const text = JSON.stringify(panel);
    assert.match(text, /\/to50/);
    assert.doesNotMatch(text, /\/to60/);
});

test('the chart\'s scope goes with every query of the panel', async () => {
    reset();
    const v = mount('?contributors=1', { plot: { scope: ['u1', 'u2'] }, attrs: { instance: 'host=web-02' } });
    const { node } = await drawn(v);
    assert.ok(asked.length >= 3);
    assert.equal(probes().length, 1, 'a combined view probes the chart\'s recording');
    assert.deepEqual(catalogAsks, [], 'the catalog covers every recording: not asked');
    for (const a of asked) assert.deepEqual(a.scope, ['u1', 'u2'], a.query);
    assert.equal(node.attrs.recording, 'Values from host=web-02, the recording this chart reads.');
    assert.match(JSON.stringify(node.attrs.requests.data ? ContributorPanel.view({ attrs: node.attrs }) : ''),
        /Values from host=web-02/);
});

test('in a comparison the panel names the baseline, which it reads', async () => {
    reset();
    const v = mount('?contributors=1', { attrs: { comparing: true } });
    const { node, panel } = await drawn(v);
    assert.equal(node.attrs.recording, 'Values from the baseline recording, which this chart draws.');
    assert.match(JSON.stringify(panel), /Values from the baseline recording/);
    for (const a of asked) assert.equal(a.captureId, 'baseline');
    assert.deepEqual(catalogAsks, ['baseline']);
    assert.equal(probes().length, 0);
});

test('a recording without per-cgroup series shows nothing new', async () => {
    reset();
    cgroupSeries = 0;
    const v = mount('?contributors=1');
    const { node, panel } = await drawn(v);
    assert.ok(node);
    assert.equal(panel, null);
    assert.deepEqual(catalogAsks, ['baseline']);
    assert.equal(probes().length, 0);
    assert.equal(tables().length, 0);
});

test('a combined view whose recording has no per-cgroup series shows nothing new', async () => {
    reset();
    cgroupSeries = 0;
    const v = mount('?contributors=1', { attrs: { instance: 'host=web-02' } });
    const { node, panel } = await drawn(v);
    assert.ok(node);
    assert.equal(panel, null);
    assert.equal(probes().length, 1);
    assert.deepEqual(catalogAsks, []);
    assert.equal(tables().length, 0);
});

test('the catalog lists the metric but the range holds no cgroup: the open panel says so', async () => {
    reset();
    rangeEmpty = true;
    const v = mount('?contributors=1');
    const { panel } = await drawn(v);
    assert.match(JSON.stringify(panel), /no per-cgroup data in the range in view/);
});

test('a failed catalog fetch is asked again once PROBE_RETRY_MS old, and then offers the panel', async () => {
    reset();
    catalogFails = true;
    const v = mount('?contributors=1');
    let clock = 0;
    v.state.contributors.now = () => clock;
    let { panel } = await drawn(v);
    assert.equal(panel, null);
    assert.equal(catalogAsks.length, 1);
    catalogFails = false;
    ({ panel } = await drawn(v));
    assert.equal(catalogAsks.length, 1, 'not before the retry interval');
    clock = PROBE_RETRY_MS;
    ({ panel } = await drawn(v));
    assert.equal(catalogAsks.length, 2);
    assert.equal(panel.tag, 'section.contributors-panel.open');
});

test('a chart with no matching metric gets no panel and sends nothing', async () => {
    reset();
    for (const plot of [
        { promql_query: 'sum(irate(network_bytes[5m]))' },
        { promql_query: 'sum by (id) (irate(cpu_usage[5m]))' },
        {
            promql_query: 'scheduler_runqueue_latency',
            opts: { id: 'busy', title: 'Latency', type: 'histogram', subtype: 'percentiles', percentiles: [0.5] },
        },
    ]) {
        const v = mount('?contributors=1', { plot });
        const { node } = await drawn(v);
        assert.equal(node, undefined, plot.promql_query);
    }
    assert.equal(asked.length, 0);
});

test('the step follows the recording\'s sampling interval', async () => {
    reset();
    const saved = META.interval;
    META.interval = 10;
    try {
        const v = mount('?contributors=1');
        await drawn(v);
        // A tenth of 10 s; 60 s / 10000 is finer.
        assert.deepEqual(tables().map((a) => a.query.match(/\[(\d+ms)\]/)[1]), ['1000ms', '1000ms']);
    } finally {
        META.interval = saved;
    }
});

test('an edited query that has not run leaves the panel on the drawn one', async () => {
    reset();
    const v = mount('?contributors=1');
    await drawn(v);
    v.state.query = 'sum(irate(scheduler_runqueue_wait[5m]))';
    let { node } = await drawn(v);
    assert.ok(node);
    assert.equal(node.attrs.requests.match.pair.host, 'cpu_usage');
    v.state.query = 'sum(irate(network_bytes[5m]))';
    ({ node } = await drawn(v));
    assert.ok(node, 'an unrun edit to an unpaired query keeps the panel');
    assert.ok(tables().every((a) => a.query.includes('cpu_usage')));
});

test('the panel reads the scope the chart was last drawn with, not the section plot\'s', async () => {
    reset();
    const v = mount('?contributors=1', { plot: { scope: ['u1'] }, attrs: { instance: 'host=web-02' } });
    await drawn(v);
    // As if the view had rerun the query with an edited scope.
    v.state.scope = ['u9'];
    v.state.ranScope = ['u9'];
    await drawn(v);
    const last = asked.slice(-2);
    for (const a of last) assert.deepEqual(a.scope, ['u9'], a.query);
    assert.deepEqual(probes().at(-1).scope, ['u9'], 'the probe reads the drawn scope too');
});

test('a scope without an instance (one agent and one service, combined): a probe, not the catalog', async () => {
    reset();
    const v = mount('?contributors=1', { plot: { scope: ['u1'] } });
    const { node, panel } = await drawn(v);
    assert.equal(probes().length, 1, 'the catalog covers every recording: the probe decides');
    assert.deepEqual(probes()[0].scope, ['u1']);
    assert.deepEqual(catalogAsks, []);
    assert.equal(node.attrs.recording, null, 'no instance: nothing to name');
    assert.ok(panel, 'the probe found per-cgroup series');
});

test('the catalog or the probe follows the scope the chart was drawn with', async () => {
    reset();
    const v = mount('?contributors=1');
    await drawn(v);
    assert.deepEqual(catalogAsks, ['baseline']);
    assert.equal(probes().length, 0);
    // As if the view had rerun the query with a scope the section plot has not.
    v.state.scope = ['u9'];
    v.state.ranScope = ['u9'];
    await drawn(v);
    assert.equal(probes().length, 1, 'drawn with a scope: the probe decides');
    assert.deepEqual(probes()[0].scope, ['u9']);
});
