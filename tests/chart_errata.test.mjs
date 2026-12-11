import { test } from 'node:test';
import assert from 'node:assert/strict';

// viewer_core touches the DOM at import; a vnode-returning `m` and a few
// stubs are enough. Safe because `node --test` runs each file in its own
// process.
const isVnode = (x) => x != null && typeof x === 'object' && 'tag' in x;
globalThis.m = (tag, ...rest) => {
    const attrs = rest.length && rest[0] != null && typeof rest[0] === 'object'
        && !Array.isArray(rest[0]) && !isVnode(rest[0]) ? rest.shift() : {};
    return { tag, attrs, children: rest.length === 1 ? rest[0] : rest };
};
globalThis.m.route = Object.assign(() => {}, { get: () => '/', set() {}, prefix: '#' });
globalThis.m.request = async () => ({ status: 'success', data: [] });
globalThis.m.redraw = () => {};
globalThis.m.trust = (s) => s;
globalThis.requestAnimationFrame = () => 0;
globalThis.window = {
    addEventListener() {}, removeEventListener() {}, location: { search: '', hash: '', pathname: '/' },
    history: { replaceState() {} }, matchMedia: () => ({ matches: false, addEventListener() {} }),
};
globalThis.document = {
    documentElement: { dataset: {}, getAttribute() {}, setAttribute() {} },
    addEventListener() {}, body: { appendChild() {} }, getElementById: () => null, querySelector: () => null,
    createElement: () => ({
        style: {}, classList: { add() {}, remove() {} }, appendChild() {}, remove() {},
        setAttribute() {}, addEventListener() {}, querySelector: () => null,
    }),
    querySelectorAll: () => [],
};
const storage = new Map();
globalThis.localStorage = {
    getItem: (k) => storage.get(k) ?? null, setItem: (k, v) => storage.set(k, v), removeItem: (k) => storage.delete(k),
};
globalThis.sessionStorage = globalThis.localStorage;
globalThis.fetch = async () => ({ ok: false, status: 404, json: async () => ({}), text: async () => '' });
globalThis.getComputedStyle = () => ({ getPropertyValue: () => '' });

const { createGroupComponent } = await import('../src/viewer/assets/lib/viewer_core.js');

const erratum = (capture) => ({
    capture, metric: 'network_bytes', severity: 'misleading',
    summary: 'Traffic includes internal interfaces.',
    condition: 'recorded by an agent before 5.20.1-alpha.3',
    reference: 'https://github.com/iopsystems/rezolus/pull/1214',
});
const walk = (node) => node == null || typeof node !== 'object' ? []
    : Array.isArray(node) ? node.flatMap(walk) : [node, ...walk(node.children)];

function notices({ compareMode = true, baselineAlias, experimentAlias, errata } = {}) {
    const Group = createGroupComponent(() => ({
        chartsState: { charts: new Map() }, heatmapEnabled: false, heatmapLoading: false,
        heatmapDataCache: new Map(), compareMode, toggles: {}, setChartToggle() {},
        baselineAlias, experimentAlias,
    }));
    const tree = Group.view({ attrs: {
        id: 'g', name: 'Network', sectionRoute: '/overview',
        plots: [{ opts: { id: 'traffic', title: 'Traffic' },
            promql_query: 'irate(network_bytes[5m])', data: [[1], [2]], errata }],
    } });
    return walk(tree).filter((n) => n.tag === 'div.chart-errata');
}
const labels = (options) => notices(options).flatMap((n) => walk(n))
    .filter((n) => n.tag === 'strong').map((n) => n.children);

test('chartErrata names the capture each finding covers in a comparison', () => {
    assert.deepEqual(labels({ errata: [erratum('baseline'), erratum('experiment')] }), [
        'Known erratum in baseline (misleading): ',
        'Known erratum in experiment (misleading): ',
    ]);
    assert.deepEqual(labels({ baselineAlias: 'control', experimentAlias: 'candidate',
        errata: [erratum('baseline'), erratum('experiment')] }), [
        'Known erratum in control (misleading): ',
        'Known erratum in candidate (misleading): ',
    ]);
});

test('chartErrata preserves the single-capture wording and handles old reports', () => {
    assert.deepEqual(labels({ compareMode: false, errata: [erratum('baseline')] }), [
        'Known erratum (misleading): ',
    ]);
    assert.deepEqual(labels({ errata: [erratum(undefined)] }), [
        'Known erratum in baseline (misleading): ',
    ]);
    assert.deepEqual(notices({ errata: [] }), []);
    assert.deepEqual(notices(), []);
});
