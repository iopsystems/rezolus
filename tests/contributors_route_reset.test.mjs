// `contributors=1` belongs to one expanded chart: going from a chart with the
// Top cgroups panel open to a section (built-in, service or source) drops it
// from the link, so the next chart opened starts with the panel closed. And
// the chart routes hand SingleChartView the section's recording
// (`instance`), which the panel names in a combined view. Drives the real
// route table from initDashboard.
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
let routes = null;
globalThis.m.route = Object.assign((root, def, table) => { routes = table; }, {
    get: () => '/cpu/chart/busy', set() {}, prefix: '#!',
});
globalThis.m.request = async () => ({ status: 'success', data: [] });
globalThis.m.mount = () => {};
globalThis.m.trust = (s) => s;
globalThis.m.redraw = () => {};
globalThis.requestAnimationFrame = () => 0;
globalThis.window = {
    addEventListener() {}, removeEventListener() {}, location: { search: '', hash: '', pathname: '/' },
    history: {
        replaceState(_s, _t, url) {
            const q = url.indexOf('?');
            const h = url.indexOf('#');
            window.location.search = q < 0 ? '' : url.slice(q, h < 0 ? url.length : h);
        },
    },
    scrollTo() {},
    matchMedia: () => ({ matches: false, addEventListener() {} }),
};
globalThis.document = {
    documentElement: { dataset: {}, getAttribute() {}, setAttribute() {} },
    addEventListener() {}, body: { appendChild() {} }, getElementById: () => null, querySelector: () => null,
    createElement: () => ({
        style: {}, classList: { add() {}, remove() {} }, appendChild() {}, remove() {},
        setAttribute() {}, addEventListener() {}, querySelector: () => null,
    }),
    querySelectorAll: () => [], title: '',
};
const storage = new Map();
globalThis.localStorage = {
    getItem: (k) => storage.get(k) ?? null, setItem: (k, v) => storage.set(k, v), removeItem: (k) => storage.delete(k),
};
globalThis.sessionStorage = globalThis.localStorage;
globalThis.fetch = async () => ({ ok: false, status: 404, json: async () => ({}), text: async () => '' });
globalThis.getComputedStyle = () => ({ getPropertyValue: () => '' });

const app = await import('../src/viewer/assets/lib/app.js');
const { SingleChartView } = await import('../src/viewer/assets/lib/features/explorers.js');
const { readViewState } = await import('../src/viewer/assets/lib/ui/url_state.js');

app.bootstrapSharedSections([
    { route: '/cpu', name: 'CPU' },
    { route: '/cpu@h2', name: 'CPU', instance: 'host=h2' },
    { route: '/service/svc', name: 'svc' },
    { route: '/service/svc@h2', name: 'svc', instance: 'host=h2' },
]);
app.initDashboard({});

// Every vnode in a tree.
const walk = (node, out = []) => {
    if (node == null || typeof node !== 'object') return out;
    if (Array.isArray(node)) { node.forEach((n) => walk(n, out)); return out; }
    out.push(node);
    walk(node.children, out);
    return out;
};

const quiet = (f) => {
    try {
        const r = f();
        if (r && typeof r.catch === 'function') r.catch(() => {});
    } catch (_) {
        // A route that cannot load its section in node; the link was
        // written before it tried.
    }
};

test('a section route drops contributors=1, and the next chart opens with the panel closed', () => {
    for (const [route, params, path] of [
        ['/:section', { section: 'overview' }, '/overview'],
        ['/service/:serviceName', { serviceName: 'svc' }, '/service/svc'],
        ['/source/:sourceName', { sourceName: 'hub' }, '/source/hub'],
    ]) {
        window.location.search = '?contributors=1&fidelity=1&from=10&to=20';
        assert.ok(routes[route], route);
        quiet(() => routes[route].onmatch(params, path));
        assert.equal(window.location.search, '?from=10&to=20', route);
        assert.equal(readViewState().contributors, false, route);
        const vnode = {
            attrs: {
                data: { groups: [{ subgroups: [{ plots: [{ promql_query: 'sum(irate(cpu_usage[5m]))', opts: { id: 'busy', title: 'Busy' } }] }] }] },
                chartId: 'busy', sectionRoute: '/cpu', applyResultToPlot: () => {},
            },
            state: {},
        };
        SingleChartView.oninit(vnode);
        assert.equal(vnode.state.cgroupsOpen, false, route);
        SingleChartView.onremove(vnode);
    }
});

test('the chart routes pass the section\'s recording to SingleChartView', async () => {
    const plot = { promql_query: 'sum(irate(cpu_usage[5m]))', opts: { id: 'busy', title: 'Busy' } };
    const payload = { groups: [{ id: 'g', subgroups: [{ plots: [plot] }] }], metadata: {}, interval: 1 };
    app.cacheSectionResponse('cpu@h2', payload);
    app.cacheSectionResponse('service/svc@h2', payload);
    const viewOf = async (route, params) => {
        let comp = null;
        try {
            comp = await routes[route].onmatch(params, '/x');
        } catch (_) {
            return null;
        }
        return comp && comp.view ? comp.view() : null;
    };
    const instanceOf = (tree) => walk(tree).find((n) => n.tag === SingleChartView)?.attrs.instance;
    assert.equal(instanceOf(await viewOf('/:section/chart/:chartId', { section: 'cpu@h2', chartId: 'busy' })), 'host=h2');
    assert.equal(instanceOf(await viewOf('/service/:serviceName/chart/:chartId', { serviceName: 'svc@h2', chartId: 'busy' })), 'host=h2');
});
