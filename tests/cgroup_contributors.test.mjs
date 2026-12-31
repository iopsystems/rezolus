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
import { formatInstant } from '../src/viewer/assets/lib/features/fidelity_panel.js';
import {
    CGROUP_PAIRS, matchPair, contributorQueries, contributorTable, promDuration,
    formatAmount, formatShare, unaccountedNote, probeQuery, probeFound, subqueryStep, SUBQUERY_POINTS,
    formatStep,
    PROBE_RETRY_MS, ContributorRequests, ContributorPanel,
} from '../src/viewer/assets/lib/features/cgroup_contributors.js';

// A minimal hyperscript for rendering the panel in node.
globalThis.m = globalThis.m || ((tag, ...rest) => {
    const attrs = rest.length && rest[0] != null && typeof rest[0] === 'object'
        && !Array.isArray(rest[0]) && !('tag' in rest[0]) ? rest.shift() : {};
    return { tag, attrs, children: rest.length === 1 ? rest[0] : rest };
});
globalThis.m.redraw = globalThis.m.redraw || (() => {});

// The note under the table as one string: the lead, then each reason.
const unaccountedText = (...args) => {
    const n = unaccountedNote(...args);
    return [n.lead, ...n.reasons].join(' | ');
};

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

test('the queries sum each step\'s increase over the range, both sides at one step', () => {
    const mm = matchPair('sum(irate(cpu_usage{state="user"}[5m])) / cpu_cores / 1000000000');
    assert.deepEqual(contributorQueries(mm, 1000, 1300.25, 1), {
        host: 'sum(sum_over_time(increase(cpu_usage{state="user"}[100ms])[300250ms:100ms]))',
        cgroups: 'sum by (name, id) (sum_over_time(increase(cgroup_cpu_usage{state="user"}[100ms])'
            + '[300250ms:100ms]))',
        step: 0.1,
    });
    assert.equal(promDuration(0), '1ms');
});

test('a range of 2^32 ms or more is written in seconds and milliseconds', () => {
    // PromQL's parser reads each number of a duration as 32 bits.
    assert.equal(promDuration((2 ** 32 - 1) / 1000), '4294967295ms');
    assert.equal(promDuration(2 ** 32 / 1000), '4294967s296ms');
    assert.equal(promDuration(17141150.007), '17141150s7ms');
    assert.equal(promDuration(86400 * 60), '5184000s');
    const mm = matchPair('sum(irate(cpu_usage[5m]))');
    const q = contributorQueries(mm, 0, 86400 * 60, 1);
    assert.equal(q.host, 'sum(sum_over_time(increase(cpu_usage[518400ms])[5184000s:518400ms]))');
});

test('the reasons for an unaccounted part: the most likely for the chart first, none that cannot apply', () => {
    const t = contributorTable(matrix([[{}, 100]]), matrix([[{ name: '/a', id: '2' }, 90]]));
    const reasons = (query) => {
        const mm = matchPair(query);
        return unaccountedNote(t, mm.pair, 0.1, mm.hostMatchers).reasons;
    };
    const SOFTIRQ = /^softirq time on an idle CPU, which the host counts as system time/;
    const LAG = 'what a task has counted since its CPU last switched tasks';
    const EDGES = 'what a cgroup counted before its first sample or after its last';
    // CPU usage: the softirq time first, unless the chart cannot hold system time.
    for (const q of ['sum(irate(cpu_usage[5m]))', 'sum(irate(cpu_usage{state="system"}[5m]))',
        'sum(irate(cpu_usage{state!="user"}[5m]))', 'sum(irate(cpu_usage{state=~"sys.*"}[5m]))',
        // A matcher on another label, and values this code cannot read.
        'sum(irate(cpu_usage{node="user"}[5m]))', 'sum(irate(cpu_usage{state=~"(?i)SYSTEM"}[5m]))',
        'sum(irate(cpu_usage{state!="\\x75ser"}[5m]))']) {
        const rs = reasons(q);
        assert.match(rs[0], SOFTIRQ, q);
        assert.equal(rs[1], EDGES, q);
        assert.ok(!rs.includes(LAG), q);
    }
    for (const q of ['sum(irate(cpu_usage{state="user"}[5m]))', 'sum(irate(cpu_usage{state!="system"}[5m]))',
        'sum(irate(cpu_usage{state=~"u.*"}[5m]))', 'sum(irate(cpu_usage{state!~"system"}[5m]))',
        // A regex matches the whole value, and every matcher must hold.
        'sum(irate(cpu_usage{state=~"sys"}[5m]))', 'sum(irate(cpu_usage{state=~"sys|user"}[5m]))',
        'sum(irate(cpu_usage{state=~".*", state!="system"}[5m]))']) {
        const rs = reasons(q);
        assert.equal(rs[0], EDGES, q);
        assert.ok(!rs.some((x) => SOFTIRQ.test(x)), q);
    }
    // Cycles and instructions: what a task counted since the last switch.
    for (const q of ['sum(irate(cpu_cycles[5m]))', 'sum(irate(cpu_instructions[5m]))']) {
        const rs = reasons(q);
        assert.deepEqual(rs.slice(0, 2), [LAG, EDGES], q);
        assert.ok(!rs.some((x) => SOFTIRQ.test(x)), q);
    }
    // Any other pair: neither.
    const rs = reasons('sum(irate(scheduler_runqueue_wait[5m]))');
    assert.equal(rs[0], EDGES);
    assert.equal(rs.length, 6);
    for (const pair of CGROUP_PAIRS) {
        assert.equal(!!pair.hostOnlyTime, pair.host === 'cpu_usage', pair.host);
        assert.equal(!!pair.lags, pair.host === 'cpu_cycles' || pair.host === 'cpu_instructions', pair.host);
    }
});

test('the subquery step: the range over 10000, no finer than a tenth of the interval, in whole ms', () => {
    assert.equal(subqueryStep(300, 1), 0.1);
    assert.equal(subqueryStep(31.43, 1), 0.1);
    assert.equal(subqueryStep(86400, 1), 8.64);
    assert.equal(subqueryStep(7200, 10), 1);
    assert.equal(subqueryStep(10, 0.1), 0.01);
    // Rounded up, so the steps never exceed SUBQUERY_POINTS.
    assert.equal(subqueryStep(100001, 1), 10.001);
    assert.equal(subqueryStep(1, 0.001), 0.001);
    // No longer than a tenth of the range: a 5 s zoom of rows 60 s apart.
    assert.equal(subqueryStep(5, 60), 0.5);
    assert.equal(subqueryStep(30, 60), 3);
    assert.equal(subqueryStep(1, 1), 0.1);
    assert.equal(subqueryStep(0.005, 1), 0.001);
    for (const [r, iv] of [[5, 60], [59, 60], [0.5, 10], [3, 1]]) {
        assert.ok(subqueryStep(r, iv) <= r / 10, `${r} s at ${iv}`);
    }
    // No interval known: 1 s.
    assert.equal(subqueryStep(60, undefined), 0.1);
    assert.equal(subqueryStep(60, 0), 0.1);
    // Under the engine's limit of 100000 steps per series, for any range.
    for (const r of [1, 59.9, 3600, 86400 * 30, 86400 * 365]) {
        for (const iv of [0.001, 0.1, 1, 15]) {
            assert.ok(r / subqueryStep(r, iv) <= SUBQUERY_POINTS + 1, `${r} s at ${iv}`);
        }
    }
});

test('xfs_log_wait_time needs no wait filter: the host has no cil time', () => {
    const all = matchPair('sum(irate(xfs_log_wait_time[5m]))');
    assert.deepEqual(all.cgroupMatchers, []);
    const space = matchPair('sum(irate(xfs_log_wait_time{wait="space"}[5m]))');
    assert.deepEqual(space.cgroupMatchers.map((x) => x.label), ['wait']);
    assert.deepEqual(space.hostMatchers, space.cgroupMatchers);
    // The counts keep their rule: the host's cil waits have no counterpart.
    assert.equal(matchPair('sum(irate(xfs_log_waits[5m]))'), null);
    assert.ok(matchPair('sum(irate(xfs_log_waits{wait="force"}[5m]))'));
});

test('ext4 pairs carry op to both sides', () => {
    for (const host of ['ext4_ops', 'ext4_op_time']) {
        const mm = matchPair(`sum(irate(${host}{op="fsync"}[5m]))`);
        assert.deepEqual(mm.cgroupMatchers, [{ label: 'op', op: '=', value: '"fsync"' }], host);
    }
});

test('a host-only or required label must be one value matched with =', () => {
    for (const q of [
        'sum(irate(cpu_migrations{direction!="to"}[5m]))',
        'sum(irate(cpu_migrations{direction=~"to"}[5m]))',
        'sum(irate(xfs_log_waits{wait!="space"}[5m]))',
        'sum(irate(xfs_log_waits{wait=~"space"}[5m]))',
        'sum(irate(xfs_log_waits{wait="cil"}[5m]))',
    ]) {
        assert.equal(matchPair(q), null, q);
    }
    assert.ok(matchPair('sum(irate(cpu_migrations{direction="from"}[5m]))'));
    // An escape PromQL reads and JSON does not: nothing offered, no throw.
    assert.equal(matchPair('sum(irate(cpu_migrations{direction="\\x74o"}[5m]))'), null);
    assert.equal(matchPair('sum(irate(xfs_log_waits{wait="sp\\x61ce"}[5m]))'), null);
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
    assert.match(unaccountedText(t, pair, 1), /^The cgroups exceed the host by 10 \(10% of the host's value\)\. It can be that: \| .*context switch/);
    const cpu = CGROUP_PAIRS.find((p) => p.host === 'cpu_usage');
    const text = unaccountedText(t, cpu, 1);
    assert.doesNotMatch(text, /context switch/);
    assert.match(text, /holds a series' last rate for up to one sampling interval past its last sample/);
    assert.match(text, /slightly different instants/);
});

test('the remainder names the step it was read at, for a short and a day-long range', () => {
    const t = contributorTable(matrix([[{}, 100e9]]), matrix([[{ name: '/a', id: '2' }, 90e9]]));
    const pair = CGROUP_PAIRS.find((p) => p.host === 'cpu_usage');
    const mm = matchPair('sum(irate(cpu_usage[5m]))');
    const short = contributorQueries(mm, 0, 31, 1).step;
    const day = contributorQueries(mm, 0, 86400, 1).step;
    assert.match(unaccountedText(t, pair, short), /\| what a cgroup counted in the last 100 ms before its last sample \(/);
    assert.match(unaccountedText(t, pair, day), /\| what a cgroup counted in the last 8\.64 s before its last sample \(/);
    assert.match(unaccountedText(t, pair, day), /\| what a cgroup counted before its first sample or after its last \|/);
    assert.match(unaccountedText(t, pair, day), /a cgroup that lived only between two steps is not counted/);
    assert.equal(formatStep(0.001), '1 ms');
    assert.equal(formatStep(0.5), '500 ms');
    assert.equal(formatStep(10.001), '10 s');
    assert.equal(formatStep(90), '1m 30s');
    assert.equal(formatStep(120), '2m');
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
    const query = async (q, start, end, step, signal, scope) => {
        calls.push({ q, start, at: end, step, scope });
        return answer(q, signal);
    };
    return { calls, query };
};

const settle = () => new Promise((r) => setTimeout(r, 0));
const CPU = 'sum(irate(cpu_usage[5m]))';

test('the probe counts the per-cgroup series over the drawn range, at its end', async () => {
    const { calls, query } = recorder(() => matrix([[{}, 3]]));
    const req = new ContributorRequests(query);
    req.probe(matchPair(CPU), { start: 0, end: 60, scope: ['u'], interval: 1 });
    await settle();
    assert.deepEqual(calls, [{
        q: 'count(sum_over_time(increase(cgroup_cpu_usage[100ms])[60000ms:100ms]))',
        start: 60, at: 60, step: 1, scope: ['u'],
    }]);
    assert.equal(req.available, true);
    assert.equal(probeQuery(matchPair('sum(irate(syscall{op="read"}[5m]))'), 0, 86400, 1),
        'count(sum_over_time(increase(cgroup_syscall{op="read"}[8640ms])[86400000ms:8640ms]))');
    assert.equal(probeFound(matrix([])), false);
    assert.equal(probeFound(matrix([[{}, 0]])), false);
    assert.equal(probeFound(matrix([[{}, 2]])), true);
});

test('a recording with no per-cgroup series is not offered the panel', async () => {
    const { calls, query } = recorder(() => matrix([]));
    const req = new ContributorRequests(query);
    req.probe(matchPair(CPU), { start: 0, end: 60, scope: null, interval: 1 });
    await settle();
    assert.equal(calls.length, 1);
    assert.equal(req.available, false);
    assert.equal(ContributorPanel.view({ attrs: { open: true, requests: req, params: { start: 0, end: 60 } } }), null);
    // Redraws send nothing more.
    req.probe(matchPair(CPU), { start: 0, end: 60, scope: null, interval: 1 });
    await settle();
    assert.equal(calls.length, 1);
});

test('a failed probe hides the panel until a later redraw asks again, not every redraw', async () => {
    let now = 1000;
    let fail = true;
    const { calls, query } = recorder(() => (fail ? { status: 'error', error: 'busy' } : matrix([[{}, 1]])));
    const req = new ContributorRequests(query, () => now);
    const params = { start: 0, end: 60, scope: null, interval: 1 };
    req.probe(matchPair(CPU), params);
    await settle();
    assert.equal(calls.length, 1);
    assert.equal(req.available, undefined, 'a failure is not "no cgroups"');
    assert.equal(ContributorPanel.view({ attrs: { open: false, requests: req, params } }), null);
    // Redraws within PROBE_RETRY_MS send nothing.
    now += PROBE_RETRY_MS - 1;
    req.probe(matchPair(CPU), params);
    await settle();
    assert.equal(calls.length, 1);
    // A later redraw asks again.
    now += 1;
    fail = false;
    req.probe(matchPair(CPU), params);
    await settle();
    assert.equal(calls.length, 2);
    assert.equal(req.available, true);
    // And so does a changed range, at once.
    fail = true;
    req.probe(matchPair(CPU), { ...params, end: 70 });
    await settle();
    assert.equal(calls.length, 3);
    req.probe(matchPair(CPU), { ...params, end: 80 });
    await settle();
    assert.equal(calls.length, 4);
});

test('a probe that throws is a failure too', async () => {
    const req = new ContributorRequests(async () => { throw new Error('network'); }, () => 0);
    req.probe(matchPair(CPU), { start: 0, end: 60, scope: null, interval: 1 });
    await settle();
    await settle();
    assert.equal(req.available, undefined);
    assert.equal(req.probeFailedAt, 0);
});

test('the panel comes back after an unmatched query: match, null, the same match', async () => {
    const { calls, query } = recorder((q) => (q.startsWith('count(') ? matrix([[{}, 1]]) : matrix([[{ name: '/a', id: '2' }, 1]])));
    const req = new ContributorRequests(query);
    const params = { start: 0, end: 60, scope: null, interval: 1 };
    req.probe(matchPair(CPU), params);
    await settle();
    req.update(true, params);
    await settle();
    assert.equal(req.available, true);
    assert.equal(req.status, 'ok');
    req.probe(null, params);
    assert.equal(req.available, false);
    assert.equal(req.key, null);
    assert.equal(req.probeKey, null);
    req.probe(matchPair(CPU), params);
    await settle();
    assert.equal(req.available, true);
    req.update(true, params);
    await settle();
    assert.equal(req.status, 'ok');
    assert.equal(calls.filter((c) => c.q.startsWith('count(')).length, 2);
    assert.equal(calls.length, 6);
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
        if (q.startsWith('count(')) return matrix([[{}, 2]]);
        if (q.startsWith('sum(sum_over_time')) return matrix([[{}, 200]]);
        return matrix([[{ name: '/a', id: '2' }, 150], [{ name: '/b', id: '3' }, 30]]);
    });
    const req = new ContributorRequests(query);
    const mm = matchPair('sum(irate(scheduler_runqueue_wait[5m])) / cpu_cores');
    req.probe(mm, { start: 0, end: 600, scope: ['u1'], interval: 1 });
    await settle();
    assert.equal(req.available, true);
    calls.length = 0;
    req.update(false, { start: 100, end: 400, scope: ['u1'], interval: 1 });
    assert.equal(calls.length, 0, 'closed, it sends nothing');
    req.update(true, { start: 100, end: 400, scope: ['u1'], interval: 1 });
    await settle();
    assert.deepEqual(calls.map((c) => [c.q, c.start, c.at, c.scope]), [
        ['sum(sum_over_time(increase(scheduler_runqueue_wait[100ms])[300000ms:100ms]))', 400, 400, ['u1']],
        ['sum by (name, id) (sum_over_time(increase(cgroup_scheduler_runqueue_wait[100ms])[300000ms:100ms]))',
            400, 400, ['u1']],
    ]);
    assert.equal(req.status, 'ok');
    assert.deepEqual(req.data.rows.map((r) => [r.name, r.share]), [['/a', 0.75], ['/b', 0.15]]);
    assert.deepEqual(req.data.unaccounted, { value: 20, share: 0.1 });
    // The same range again sends nothing; a new one sends both again.
    req.update(true, { start: 100, end: 400, scope: ['u1'], interval: 1 });
    req.update(true, { start: 200, end: 400, scope: ['u1'], interval: 1 });
    await settle();
    assert.equal(calls.length, 4);
});

// A query function whose answers are released by hand, in any order.
const deferred = () => {
    const pending = [];
    const query = (q, start, end) => new Promise((resolve, reject) => {
        pending.push({ q, end, resolve, reject });
    });
    return { pending, query };
};

test('an answer that arrives after the range changed is dropped', async () => {
    const { pending, query } = deferred();
    const req = new ContributorRequests(query);
    req.available = true;
    req.match = matchPair(CPU);
    req.update(true, { start: 0, end: 100, scope: null, interval: 1 });
    req.update(true, { start: 0, end: 50, scope: null, interval: 1 });
    assert.equal(pending.length, 4);
    // The new range answers first.
    pending[2].resolve(matrix([[{}, 10]]));
    pending[3].resolve(matrix([[{ name: '/new', id: '2' }, 5]]));
    await settle();
    assert.deepEqual(req.data.rows.map((r) => r.name), ['/new']);
    // Then the old one, which changes nothing.
    pending[0].resolve(matrix([[{}, 99]]));
    pending[1].resolve(matrix([[{ name: '/old', id: '3' }, 9]]));
    await settle();
    assert.deepEqual(req.data.rows.map((r) => r.name), ['/new']);
    assert.equal(req.range.end, 50);
});

test('an old range failing after the range changed does not show an error', async () => {
    const { pending, query } = deferred();
    const req = new ContributorRequests(query);
    req.available = true;
    req.match = matchPair(CPU);
    req.update(true, { start: 0, end: 100, scope: null, interval: 1 });
    req.update(true, { start: 0, end: 50, scope: null, interval: 1 });
    pending[0].reject(new Error('timeout'));
    await settle();
    assert.equal(req.status, 'loading');
    pending[2].resolve(matrix([[{}, 10]]));
    pending[3].resolve(matrix([[{ name: '/new', id: '2' }, 5]]));
    await settle();
    assert.equal(req.status, 'ok');
});

test('a probe answer for an old range is dropped', async () => {
    const { pending, query } = deferred();
    const req = new ContributorRequests(query);
    req.probe(matchPair(CPU), { start: 0, end: 100, scope: null, interval: 1 });
    await settle();
    req.probe(matchPair(CPU), { start: 0, end: 50, scope: null, interval: 1 });
    await settle();
    assert.equal(pending.length, 2);
    pending[1].resolve(matrix([]));
    await settle();
    assert.equal(req.available, false);
    pending[0].resolve(matrix([[{}, 4]]));
    await settle();
    assert.equal(req.available, false);
});

test('a failed answer is an error, and closing the panel clears it', async () => {
    const { query } = recorder((q) => (q.startsWith('sum by') ? { status: 'error', error: 'too many points' } : matrix([[{}, 1]])));
    const req = new ContributorRequests(query);
    req.available = true;
    req.match = matchPair(CPU);
    req.update(true, { start: 0, end: 60, scope: null, interval: 1 });
    await settle();
    assert.equal(req.status, 'error');
    assert.equal(req.error, 'too many points');
    assert.equal(req.data, null);
    const view = JSON.stringify(ContributorPanel.view({
        attrs: { open: true, onToggle() {}, requests: req, params: { start: 0, end: 60, scope: null, interval: 1 } },
    }));
    assert.match(view, /could not be read: too many points/);
    req.update(false, { start: 0, end: 60, scope: null, interval: 1 });
    assert.equal(req.status, 'idle');
});

test('a range with no per-cgroup series says so', async () => {
    const { query } = recorder(() => matrix([]));
    const req = new ContributorRequests(query);
    req.available = true;
    req.match = matchPair(CPU);
    req.update(true, { start: 5000, end: 6000, scope: null, interval: 1 });
    await settle();
    assert.equal(req.status, 'nodata');
});

test('the table states the end of the range in local time, the rows, the rest and the remainder', async () => {
    const { query } = recorder((q) => {
        if (q.startsWith('sum(sum_over_time')) return matrix([[{}, 100e9]]);
        return matrix([[{ name: '/a', id: '2' }, 60e9], [{ name: '/b', id: '3' }, 30e9]]);
    });
    const req = new ContributorRequests(query);
    req.available = true;
    req.match = matchPair(CPU);
    const params = { start: 1700000000, end: 1700000300.5, scope: null, interval: 1 };
    req.update(true, params);
    await settle();
    const text = JSON.stringify(ContributorPanel.view({ attrs: { open: true, onToggle() {}, requests: req, params } }));
    assert.ok(text.includes(`(to ${formatInstant(1700000300.5)})`), text);
    assert.doesNotMatch(text, /Z\)/);
    assert.match(text, /"\/a"/);
    assert.match(text, /60 s/);
    assert.match(text, /No cgroup accounts for 10 s \(10% of the host's value\)\. It can be:/);
    const items = [];
    const walk = (v) => {
        if (Array.isArray(v)) { v.forEach(walk); return; }
        if (v && typeof v === 'object') {
            if (v.tag === 'li') items.push(v.children);
            walk(v.children);
        }
    };
    walk(ContributorPanel.view({ attrs: { open: true, onToggle() {}, requests: req, params } }));
    assert.deepEqual(items, [
        'softirq time on an idle CPU, which the host counts as system time and charges to no cgroup',
        'what a cgroup counted before its first sample or after its last',
        'what a cgroup counted in the last 100 ms before its last sample (the table is read in steps '
            + 'of that length, and a cgroup that lived only between two steps is not counted)',
        'what tasks counted in a scheduler autogroup (a session in the root CPU cgroup, while '
            + 'kernel.sched_autogroup_enabled is 1), in a recording from an agent from 5.18 on that did not publish it; '
            + 'a current agent counts every autogroup in one row, autogroups',
        'counts in cgroups the agent had no name for yet',
        'counts in cgroups with an id of 4096 or above',
        'counts lost when a removed cgroup\'s slot was reused',
    ]);
});

test('an old probe failing after the range changed leaves no failure behind', async () => {
    const { pending, query } = deferred();
    const req = new ContributorRequests(query, () => 5);
    req.probe(matchPair(CPU), { start: 0, end: 100, scope: null, interval: 1 });
    await settle();
    req.probe(matchPair(CPU), { start: 0, end: 50, scope: null, interval: 1 });
    await settle();
    pending[0].reject(new Error('timeout'));
    await settle();
    assert.equal(req.probeFailedAt, null);
    pending[1].resolve(matrix([[{}, 1]]));
    await settle();
    assert.equal(req.available, true);
});

test('the probe and the table each call onDone once they answer', async () => {
    const { query } = recorder((q) => (q.startsWith('count(') ? matrix([[{}, 1]]) : matrix([[{ name: '/a', id: '2' }, 1]])));
    const req = new ContributorRequests(query);
    const params = { start: 0, end: 60, scope: null, interval: 1 };
    let probed = 0;
    let read = 0;
    req.probe(matchPair(CPU), params, () => { probed++; });
    await settle();
    assert.equal(probed, 1);
    req.update(true, params, () => { read++; });
    await settle();
    assert.equal(read, 1);
    // A catalog answer too.
    const cat = new ContributorRequests(query, undefined,
        async () => ({ metrics: [{ name: 'cgroup_cpu_usage', series_count: 1 }] }));
    let done = 0;
    cat.probe(matchPair(CPU), { ...params, catalog: true }, () => { done++; });
    await settle();
    await settle();
    assert.equal(done, 1);
    assert.equal(cat.available, true);
});

test('a scope that changes asks again, for the probe and for the table', async () => {
    const { calls, query } = recorder((q) => (q.startsWith('count(') ? matrix([[{}, 1]]) : matrix([[{ name: '/a', id: '2' }, 1]])));
    const req = new ContributorRequests(query);
    const params = { start: 0, end: 60, scope: ['u1'], interval: 1 };
    req.probe(matchPair(CPU), params);
    await settle();
    req.probe(matchPair(CPU), { ...params, scope: ['u2'] });
    await settle();
    assert.deepEqual(calls.map((c) => c.scope), [['u1'], ['u2']]);
    req.update(true, params);
    await settle();
    req.update(true, { ...params, scope: ['u2'] });
    await settle();
    assert.deepEqual(calls.slice(2).map((c) => c.scope), [['u1'], ['u1'], ['u2'], ['u2']]);
});

test('where the catalog covers the chart\'s recording, it decides, once, whatever the range', async () => {
    const { calls, query } = recorder(() => matrix([[{}, 1]]));
    let asks = 0;
    let listed = [{ name: 'cpu_usage', series_count: 4 }, { name: 'cgroup_cpu_usage', series_count: 3 }];
    const catalog = async () => { asks++; return { source: 'rezolus', metrics: listed }; };
    const req = new ContributorRequests(query, undefined, catalog);
    req.probe(matchPair(CPU), { start: 0, end: 60, scope: null, interval: 1, catalog: true });
    await settle();
    await settle();
    assert.equal(req.available, true);
    req.probe(matchPair(CPU), { start: 10, end: 40, scope: null, interval: 1, catalog: true });
    await settle();
    assert.equal(asks, 1);
    assert.equal(calls.length, 0, 'no probe query');
    // Another pair reads the catalog it already has.
    req.probe(matchPair('sum(irate(scheduler_runqueue_wait[5m]))'), { start: 0, end: 60, scope: null, interval: 1, catalog: true });
    await settle();
    await settle();
    assert.equal(asks, 1);
    assert.equal(req.available, false, 'not in the catalog');
    // A metric listed with no series is not there.
    listed = [{ name: 'cgroup_cpu_usage', series_count: 0 }];
    const empty = new ContributorRequests(query, undefined, catalog);
    empty.probe(matchPair(CPU), { start: 0, end: 60, scope: null, interval: 1, catalog: true });
    await settle();
    await settle();
    assert.equal(empty.available, false);
    // Without `catalog`, the probe query.
    const scoped = new ContributorRequests(query, undefined, catalog);
    scoped.probe(matchPair(CPU), { start: 0, end: 60, scope: ['u'], interval: 1, catalog: false });
    await settle();
    assert.equal(calls.length, 1);
    assert.match(calls[0].q, /^count\(/);
});

test('the panel gives a user-time chart no softirq reason', () => {
    const req = new ContributorRequests(async () => ({}));
    req.available = true;
    req.match = matchPair('sum(irate(cpu_usage{state="user"}[5m]))');
    req.update = () => {};
    req.status = 'ok';
    req.data = contributorTable(matrix([[{}, 100]]), matrix([[{ name: '/a', id: '2' }, 90]]));
    req.range = { start: 0, end: 60 };
    req.queries = { step: 0.1 };
    const text = JSON.stringify(ContributorPanel.view({ attrs: { open: true, onToggle() {}, requests: req, params: {} } }));
    assert.match(text, /No cgroup accounts for/);
    assert.doesNotMatch(text, /softirq/);
});
