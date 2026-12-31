// The expanded chart's Top cgroups panel (features/cgroup_contributors.js):
// which chart queries are offered it (the pair list and matchPair), the two
// queries it sends, the table it computes from their answers (shares, the
// rest, the part no cgroup accounts for), and that a chart with no pair, or
// a recording with no per-cgroup series, gets nothing.
import { test } from 'node:test';
import assert from 'node:assert';
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import {
    CGROUP_PAIRS, matchPair, contributorQueries, contributorTable, promDuration,
    formatAmount, formatShare, unaccountedText, probeQuery, probeEnd, clampToData, ContributorRequests, ContributorPanel,
} from '../src/viewer/assets/lib/features/cgroup_contributors.js';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

// Every metric name the agent's samplers register.
const samplerMetricNames = () => {
    const names = new Set();
    const walk = (dir) => {
        for (const entry of readdirSync(dir)) {
            const p = join(dir, entry);
            if (statSync(p).isDirectory()) walk(p);
            else if (entry.endsWith('.rs')) {
                for (const mm of readFileSync(p, 'utf8').matchAll(/name = "([a-z0-9_]+)"/g)) names.add(mm[1]);
            }
        }
    };
    walk(join(ROOT, 'src/agent/samplers'));
    return names;
};

test('every pair names a host counter and a per-cgroup counter the agent registers', () => {
    const names = samplerMetricNames();
    for (const p of CGROUP_PAIRS) {
        assert.ok(names.has(p.host), `${p.host} is registered`);
        assert.ok(names.has(p.cgroup), `${p.cgroup} is registered`);
        assert.equal(p.cgroup, `cgroup_${p.host}`, 'a per-cgroup counter is the host one, prefixed');
    }
});

test('the pair list is the reviewed one', () => {
    assert.deepEqual(CGROUP_PAIRS.map((p) => p.host).sort(), [
        'cpu_cycles', 'cpu_instructions', 'cpu_migrations', 'cpu_usage', 'cpu_usage_exited_tasks',
        'ext4_op_time', 'ext4_ops', 'pagecache_pages_added', 'pagecache_read_bytes', 'pagecache_reads',
        'scheduler_context_switch', 'scheduler_runqueue_wait', 'scheduler_uninterruptible_wait',
        'syscall', 'xfs_log_wait_time', 'xfs_log_waits',
    ]);
    // Left out: the host's scheduler_offcpu is a histogram, and
    // cpu_tlb_flush's reasons differ between the sides on ARM64 and in
    // the host's `unknown`.
    assert.equal(matchPair('sum(irate(scheduler_offcpu[5m]))'), null);
    assert.equal(matchPair('sum(irate(cpu_tlb_flush[5m]))'), null);
});

test('the CPU and runqueue charts of the built-in sections are offered the table', () => {
    const busy = matchPair('sum(irate(cpu_usage[5m])) / cpu_cores / 1000000000');
    assert.equal(busy.pair.cgroup, 'cgroup_cpu_usage');
    assert.deepEqual(busy.cgroupMatchers, []);
    const user = matchPair('sum(irate(cpu_usage{state="user"}[5m])) / cpu_cores / 1000000000');
    assert.deepEqual(user.cgroupMatchers, [{ label: 'state', op: '=', value: '"user"' }]);
    assert.equal(matchPair('sum(irate(scheduler_runqueue_wait[5m])) / cpu_cores').pair.cgroup,
        'cgroup_scheduler_runqueue_wait');
    assert.ok(matchPair('sum(irate(scheduler_context_switch{kind="involuntary"}[5m]))'));
    assert.ok(matchPair('sum(irate(syscall{op="read"}[5m]))'));
    assert.ok(matchPair('sum(rate(syscall[1m])) * 2.5e-1'));
});

test('a node selection or a recording restriction is sent to both sides', () => {
    const mm = matchPair('sum(irate(cpu_usage{node="web-01", state="system"}[5m]))');
    assert.deepEqual(mm.cgroupMatchers.map((x) => x.label), ['node', 'state']);
    assert.deepEqual(mm.hostMatchers, mm.cgroupMatchers);
});

test('charts that cannot be attributed are not offered the table', () => {
    for (const q of [
        'histogram_quantile(0.99, scheduler_runqueue_latency)',
        'sum(histogram_irate(scheduler_runqueue_latency))',
        'sum by (id) (irate(cpu_usage[5m])) / 1000000000',
        'sum(irate(cpu_usage{id="3"}[5m]))',
        'avg(irate(cpu_usage[5m]))',
        'sum(irate(cpu_usage[5m])) / sum(irate(cpu_cycles[5m]))',
        'sum(irate(cgroup_cpu_usage[5m]))',
        'sum(irate(network_bytes[5m]))',
        'sum(irate(cpu_usage[5m])) + 1',
        // Both migration directions: each migration counted twice.
        'sum(irate(cpu_migrations[5m]))',
        'sum(irate(cpu_migrations{direction=~"to|from"}[5m]))',
        // The host's wait="cil" has no cgroup counterpart.
        'sum(irate(xfs_log_waits[5m]))',
        'sum(irate(xfs_log_waits{wait="cil"}[5m]))',
        'sum(irate(pagecache_reads{mount="/"}[5m]))',
        '',
        null,
    ]) {
        assert.equal(matchPair(q), null, String(q));
    }
});

test('a label only the host has is dropped from the cgroup side; a shared one is kept', () => {
    const mig = matchPair('sum(irate(cpu_migrations{direction="to"}[5m]))');
    assert.deepEqual(mig.hostMatchers.map((x) => x.label), ['direction']);
    assert.deepEqual(mig.cgroupMatchers, []);
    const xfs = matchPair('sum(irate(xfs_log_waits{wait="space"}[5m]))');
    assert.deepEqual(xfs.cgroupMatchers.map((x) => x.label), ['wait']);
});

test('the queries are the host total and each cgroup, increases over the range', () => {
    const mm = matchPair('sum(irate(cpu_usage{state="user"}[5m])) / cpu_cores / 1000000000');
    assert.deepEqual(contributorQueries(mm, 1000, 1300.25), {
        host: 'sum(increase(cpu_usage{state="user"}[300250ms]))',
        cgroups: 'sum by (name, id) (increase(cgroup_cpu_usage{state="user"}[300250ms]))',
    });
    assert.equal(promDuration(0), '1ms');
});

const matrix = (rows) => ({
    status: 'success',
    data: { resultType: 'matrix', result: rows.map(([metric, v]) => ({ metric, values: [[1300, String(v)]] })) },
});

test('shares are of the host value; the top ten, then the rest, then the part no cgroup accounts for', () => {
    const cgroups = Array.from({ length: 12 }, (_, i) => [{ name: `/c${i}`, id: String(i + 2) }, (i + 1) * 10]);
    // 10 + 20 + ... + 120 = 780 of 1000.
    const t = contributorTable(matrix([[{}, 1000]]), matrix(cgroups));
    assert.equal(t.host, 1000);
    assert.equal(t.total, 780);
    assert.equal(t.cgroups, 12);
    assert.deepEqual(t.rows.map((r) => r.name), ['/c11', '/c10', '/c9', '/c8', '/c7', '/c6', '/c5', '/c4', '/c3', '/c2']);
    assert.equal(t.rows[0].share, 0.12);
    assert.equal(t.rows[0].id, '13');
    assert.deepEqual(t.rest, { count: 2, value: 30, share: 0.03 });
    assert.deepEqual(t.unaccounted, { value: 220, share: 0.22 });
    const shares = t.rows.reduce((s, r) => s + r.share, 0) + t.rest.share + t.unaccounted.share;
    assert.ok(Math.abs(shares - 1) < 1e-12);
});

test('a cgroup that counted nothing is not a row, and is counted apart', () => {
    const t = contributorTable(matrix([[{}, 100]]), matrix([
        [{ name: '/a', id: '2' }, 60], [{ name: '/b', id: '3' }, 0], [{ name: '/c', id: '4' }, 0],
    ]));
    assert.deepEqual(t.rows.map((r) => r.name), ['/a']);
    assert.equal(t.rest, null);
    assert.equal(t.idle, 2);
    assert.equal(t.cgroups, 3);
});

test('cgroups that exceed the host give a negative remainder', () => {
    const t = contributorTable(matrix([[{}, 100]]), matrix([[{ name: '/a', id: '2' }, 70], [{ name: '/b', id: '3' }, 40]]));
    assert.deepEqual(t.unaccounted, { value: -10, share: -0.1 });
    assert.equal(t.rest, null);
    const pair = CGROUP_PAIRS.find((p) => p.host === 'cpu_cycles');
    assert.match(unaccountedText(t, pair), /^The cgroups exceed the host by 10 \(10% of the host's value\)\. .*context switch/);
});

test('unnamed cgroups and cgroups sharing a name are rows of their own; ties go by name', () => {
    const t = contributorTable(matrix([[{}, 100]]), matrix([
        [{ name: '/x', id: '43' }, 10], [{ name: '/x', id: '44' }, 10], [{ id: '0' }, 10], [{ name: '/a', id: '9' }, 10],
    ]));
    assert.deepEqual(t.rows.map((r) => [r.name, r.id]), [[null, '0'], ['/a', '9'], ['/x', '43'], ['/x', '44']]);
});

test('with no host value, or a host value of zero, there is no share', () => {
    const none = contributorTable(matrix([]), matrix([[{ name: '/a', id: '2' }, 5]]));
    assert.equal(none.host, null);
    assert.equal(none.unaccounted, null);
    assert.equal(none.rows[0].share, null);
    const zero = contributorTable(matrix([[{}, 0]]), matrix([[{ name: '/a', id: '2' }, 5]]));
    assert.equal(zero.rows[0].share, null);
});

test('values are written in their unit', () => {
    assert.equal(formatAmount(2.39e12, 'nanoseconds'), '2390 s');
    assert.equal(formatAmount(1.5e6, 'nanoseconds'), '1.5 ms');
    assert.equal(formatAmount(2048, 'bytes'), '2 KiB');
    assert.equal(formatAmount(1688592, 'syscalls'), '1.69M syscalls');
    assert.equal(formatShare(0.1234), '12.3%');
    assert.equal(formatShare(0.0004), '<0.1%');
});

// A query function that records what it is asked and answers from `answer`.
const recorder = (answer) => {
    const calls = [];
    const query = async (q, start, end, step, signal, scope, rateMode = 'grid') => {
        calls.push({ q, start, at: end, step, scope, ...(rateMode === 'raw' ? { raw: true } : {}) });
        return answer(q, rateMode);
    };
    return { calls, query };
};

const settle = () => new Promise((r) => setTimeout(r, 0));

test('a recording with no per-cgroup series is not offered the panel', async () => {
    const { calls, query } = recorder(() => matrix([]));
    const req = new ContributorRequests(query);
    req.probe(matchPair('sum(irate(cpu_usage[5m]))'), { start: 0, end: 60, scope: null });
    await settle();
    await settle();
    assert.deepEqual(calls[0], { q: 'sum(increase(cgroup_cpu_usage[60000ms]))', start: 0, at: 60, step: 0.6, scope: null });
    // Nothing on the grid: asked again in raw mode.
    assert.deepEqual(calls[1], { ...calls[0], raw: true });
    assert.equal(calls.length, 2);
    assert.equal(req.available, false);
    assert.equal(ContributorPanel.view({ attrs: { open: true, requests: req, params: { start: 0, end: 60 } } }), null);
});

test('a metric the recording lacks (a query error) is not offered either', async () => {
    const { query } = recorder(() => ({ status: 'error', error: 'no such metric' }));
    const req = new ContributorRequests(query);
    req.probe(matchPair('sum(irate(cpu_usage[5m]))'), { start: 0, end: 60, scope: null });
    await settle();
    await settle();
    assert.equal(req.available, false);
});

test('a chart with no pair sends nothing', async () => {
    const { calls, query } = recorder(() => matrix([]));
    const req = new ContributorRequests(query);
    req.probe(null, { start: 0, end: 60 });
    req.update(true, { start: 0, end: 60 });
    await settle();
    assert.equal(calls.length, 0);
    assert.equal(req.available, false);
});

test('open, it sends the two queries at the end of the range in view, with the chart scope', async () => {
    const { calls, query } = recorder((q) => {
        if (q.startsWith('sum(increase(cgroup_')) return matrix([[{}, 1]]);
        if (q.startsWith('sum(increase')) return matrix([[{}, 200]]);
        return matrix([[{ name: '/a', id: '2' }, 150], [{ name: '/b', id: '3' }, 30]]);
    });
    const req = new ContributorRequests(query);
    const mm = matchPair('sum(irate(scheduler_runqueue_wait[5m])) / cpu_cores');
    req.probe(mm, { start: 0, end: 600, scope: ['u1'] });
    await settle();
    assert.equal(req.available, true);
    calls.length = 0;
    req.update(false, { start: 100, end: 400, scope: ['u1'] });
    assert.equal(calls.length, 0, 'closed, it sends nothing');
    req.update(true, { start: 100, end: 400, scope: ['u1'] });
    await settle();
    assert.deepEqual(calls.map((c) => [c.q, c.at, c.scope]), [
        ['sum(increase(scheduler_runqueue_wait[300000ms]))', 400, ['u1']],
        ['sum by (name, id) (increase(cgroup_scheduler_runqueue_wait[300000ms]))', 400, ['u1']],
    ]);
    assert.equal(req.status, 'ok');
    assert.deepEqual(req.data.rows.map((r) => [r.name, r.share]), [['/a', 0.75], ['/b', 0.15]]);
    assert.deepEqual(req.data.unaccounted, { value: 20, share: 0.1 });
    // The same range again sends nothing; a new one sends both again.
    req.update(true, { start: 100, end: 400, scope: ['u1'] });
    req.update(true, { start: 200, end: 400, scope: ['u1'] });
    await settle();
    assert.equal(calls.length, 4);
});

test('the probe reads the cgroup sum at 100 points of the drawn range, and finds where it ends', () => {
    const mm = matchPair('sum(irate(cpu_usage{state="user"}[5m]))');
    assert.deepEqual(probeQuery(mm, 0, 300), {
        query: 'sum(increase(cgroup_cpu_usage{state="user"}[60000ms]))', start: 0, end: 300, step: 3,
    });
    assert.equal(probeQuery(mm, 0, 100000).query, 'sum(increase(cgroup_cpu_usage{state="user"}[1000000ms]))');
    assert.equal(probeEnd(matrix([])), null);
    assert.equal(probeEnd({ status: 'success', data: { result: [{ metric: {}, values: [[10, '1'], [20, '2'], [30, 'NaN']] }] } }), 20);
});

test('a range reaching past the data by more than a probe step ends at the data', () => {
    const params = { start: 100, end: 1000, scope: ['u'] };
    assert.equal(clampToData(params, 995, 10), params);
    assert.equal(clampToData(params, null, 10), params);
    assert.deepEqual(clampToData(params, 500, 10), { start: 100, end: 500, scope: ['u'], clamped: true });
    assert.equal(clampToData(params, 50, 10), null);
});

test('in a range past the recording data the panel says so and sends nothing', async () => {
    const { calls, query } = recorder(() => ({
        status: 'success', data: { result: [{ metric: {}, values: [[100, '1'], [200, '1']] }] },
    }));
    const req = new ContributorRequests(query);
    req.probe(matchPair('sum(irate(syscall[5m]))'), { start: 0, end: 10000, scope: ['u2'] });
    await settle();
    assert.equal(req.available, true);
    assert.equal(req.dataEnd, 200);
    calls.length = 0;
    req.update(true, { start: 5000, end: 10000, scope: ['u2'] });
    assert.equal(req.status, 'nodata');
    assert.equal(calls.length, 0);
    // A range that reaches past it is read up to the data's end.
    req.update(true, { start: 0, end: 10000, scope: ['u2'] });
    await settle();
    assert.deepEqual(calls.map((c) => [c.at, c.q]), [
        [200, 'sum(increase(syscall[200000ms]))'],
        [200, 'sum by (name, id) (increase(cgroup_syscall[200000ms]))'],
    ]);
});

test('a recording shorter than a probe step is found by the raw probe, and read up to its last sample', async () => {
    const { calls, query } = recorder((q, mode) => {
        if (q.startsWith('sum(increase(cgroup_')) {
            return mode === 'raw'
                ? { status: 'success', data: { result: [{ metric: {}, values: [[1000, '1'], [1030, '2']] }] } }
                : matrix([]);
        }
        return matrix([[{}, 1]]);
    });
    const req = new ContributorRequests(query);
    req.probe(matchPair('sum(irate(cpu_usage[5m]))'), { start: 0, end: 1e6, scope: ['u'] });
    await settle();
    await settle();
    assert.equal(req.available, true);
    assert.equal(req.dataEnd, 1030);
    calls.length = 0;
    req.update(true, { start: 0, end: 1e6, scope: ['u'] });
    await settle();
    assert.deepEqual(calls.map((c) => c.at), [1030, 1030]);
});
