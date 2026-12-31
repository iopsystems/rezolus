// The expanded chart's Top cgroups panel: for a chart of a host-wide counter
// that has a per-cgroup counterpart, which cgroups make up its value over the
// range in view, each one's share of the host's value, and the part no
// cgroup accounts for.
//
// Offered only when the chart's query is a plain sum of one host counter in
// CGROUP_PAIRS (`matchPair`) and the recording has that pair's per-cgroup
// series over the chart's drawn range: one probe, an instant query that
// counts them (`probeQuery`), sent when the view opens with the panel open
// or closed. Open, the panel sends two instant queries at the end of the
// range in view (`contributorQueries`): what the host counted over the
// range, and what each cgroup did. Each is a subquery that sums the
// increase over every step of the range (`subqueryStep`), so a cgroup that
// exited, or whose slot was given to another cgroup, inside the range keeps
// what it counted, and a range reaching past the end of the data reads the
// part the data cover. All three go through the range query API, which the
// server and the WASM viewer both answer, so no backend has its own code for
// this panel.

import { formatInstant } from './fidelity_panel.js';

// A pair of a host-wide counter and its per-cgroup counter whose sum over
// cgroups should equal the host's value (see the BPF programs each `note`
// names). Every event is charged to one cgroup, the task's cpu controller
// task group, never also to its ancestors, so nested cgroups are not counted
// twice; the root cgroup is recorded as `/`. What no cgroup accounts for can
// be counts in a cgroup the agent had no name for yet (a slot with counts
// but no name is not published), in cgroups whose id is past the sampler's
// MAX_CGROUPS (4096), or counts lost when a removed cgroup's slot was
// reused.
//
// `carry`: labels a host matcher may name; the matcher is sent to both
// sides. `hostOnly`: a label the host must be filtered on (to one of the
// listed values) and the cgroup side does not have. `require`: a label the
// host must be filtered on (to one of the listed values), sent to both
// sides. Any other label on the host side means the cgroup side cannot be
// filtered the same way, and the chart is not offered the table. `unit` is
// the counters' unit.
export const CGROUP_PAIRS = [
    {
        host: 'cpu_usage', cgroup: 'cgroup_cpu_usage', carry: ['state'],
        unit: 'nanoseconds',
        note: 'cpu/linux/usage: both sides take the same utime/stime delta in cpuacct_account_field.',
    },
    {
        host: 'cpu_usage_exited_tasks', cgroup: 'cgroup_cpu_usage_exited_tasks',
        unit: 'nanoseconds',
        note: 'cpu/linux/usage: both are folded from one task_cpu_usage value at exit.',
    },
    {
        host: 'cpu_cycles', cgroup: 'cgroup_cpu_cycles', lags: true,
        note: 'cpu/linux/perf: the cgroup side is charged at the next context switch, so over a short range it lags or exceeds the host.',
    },
    {
        host: 'cpu_instructions', cgroup: 'cgroup_cpu_instructions', lags: true,
        note: 'cpu/linux/perf: as cpu_cycles.',
    },
    {
        host: 'scheduler_runqueue_wait', cgroup: 'cgroup_scheduler_runqueue_wait',
        unit: 'nanoseconds',
        note: 'scheduler: the same delta at sched_switch, charged to the task switched in.',
    },
    {
        host: 'scheduler_uninterruptible_wait', cgroup: 'cgroup_scheduler_uninterruptible_wait',
        unit: 'nanoseconds',
        note: 'scheduler: the same off-CPU delta at sched_switch.',
    },
    {
        host: 'scheduler_context_switch', cgroup: 'cgroup_scheduler_context_switch', carry: ['kind'],
        note: 'scheduler: both charged to the task switched out, the idle task excluded on both.',
    },
    {
        host: 'cpu_migrations', cgroup: 'cgroup_cpu_migrations', hostOnly: { direction: ['to', 'from'] },
        note: 'scheduler: each migration counts once per direction on the host, once on the cgroup.',
    },
    {
        host: 'syscall', cgroup: 'cgroup_syscall', carry: ['op'],
        unit: 'syscalls',
        note: 'syscall: the same sys_enter, per op group.',
    },
    {
        host: 'pagecache_reads', cgroup: 'cgroup_pagecache_reads',
        note: 'memory/linux/pagecache: the same call.',
    },
    {
        host: 'pagecache_read_bytes', cgroup: 'cgroup_pagecache_read_bytes', unit: 'bytes',
        note: 'memory/linux/pagecache: the same call.',
    },
    {
        host: 'pagecache_pages_added', cgroup: 'cgroup_pagecache_pages_added', unit: 'pages',
        note: 'memory/linux/pagecache: the same call, charged to the adding task.',
    },
    {
        host: 'xfs_log_waits', cgroup: 'cgroup_xfs_log_waits',
        require: { wait: ['space', 'force'] },
        note: 'xfs/linux/log: per wait; the host\'s wait="cil" has no cgroup counterpart.',
    },
    {
        host: 'xfs_log_wait_time', cgroup: 'cgroup_xfs_log_wait_time',
        carry: ['wait'], unit: 'nanoseconds',
        note: 'xfs/linux/log: wait_end adds the time of a space or force wait to both; the host has no cil time.',
    },
    {
        host: 'ext4_ops', cgroup: 'cgroup_ext4_ops', carry: ['op'], unit: 'operations',
        note: 'ext4/linux/ops: the same op_end, per op.',
    },
    {
        host: 'ext4_op_time', cgroup: 'cgroup_ext4_op_time', carry: ['op'],
        unit: 'nanoseconds',
        note: 'ext4/linux/ops: as ext4_ops.',
    },
];

// Labels that name the recording or host a series comes from rather than
// what it counts: a matcher on one (a node selection, a combined view's
// restriction to one recording) is sent to both sides.
export const IDENTITY_LABELS = ['node', 'endpoint', 'source', 'host', 'alias', 'instance'];

const PAIR_BY_HOST = new Map(CGROUP_PAIRS.map((p) => [p.host, p]));

const NAME = '[a-zA-Z_:][a-zA-Z0-9_:]*';
const STRING = '"(?:[^"\\\\]|\\\\.)*"';
const MATCHER = new RegExp(`^\\s*([a-zA-Z_][a-zA-Z0-9_]*)\\s*(=~|!~|!=|=)\\s*(${STRING})\\s*$`);
// sum(rate|irate|increase(<metric>{...}[<window>])), then any number of
// scalar factors (`/ cpu_cores / 1000000000`), which scale every value
// alike and so leave the shares as they are.
const QUERY = new RegExp(
    `^\\s*sum\\s*\\(\\s*(?:irate|rate|increase)\\s*\\(\\s*(${NAME})\\s*(\\{[^{}]*\\})?\\s*`
    + '\\[[^\\]]+\\]\\s*\\)\\s*\\)'
    + '((?:\\s*[*/]\\s*(?:[0-9]*\\.?[0-9]+(?:[eE][+-]?[0-9]+)?|cpu_cores))*)\\s*$',
);

// Split a selector's braces (`{a="x", b=~"y"}`) into matchers, or null when
// one is not of the form label op "string".
const parseMatchers = (braces) => {
    if (!braces) return [];
    const body = braces.slice(1, -1);
    const parts = [];
    let current = '';
    let inString = false;
    for (let i = 0; i < body.length; i++) {
        const c = body[i];
        if (inString && c === '\\') { current += c + (body[i + 1] ?? ''); i++; continue; }
        if (c === '"') inString = !inString;
        if (c === ',' && !inString) { parts.push(current); current = ''; continue; }
        current += c;
    }
    if (current.trim()) parts.push(current);
    const matchers = [];
    for (const part of parts) {
        const mm = part.match(MATCHER);
        if (!mm) return null;
        matchers.push({ label: mm[1], op: mm[2], value: mm[3] });
    }
    return matchers;
};

const unquote = (s) => JSON.parse(s);

// The pair a chart's query reads, and the matchers each side is sent with:
// `{ pair, hostMatchers, cgroupMatchers }`, or null when the query is not a
// plain sum of a paired host counter, or filters it on a label the cgroup
// side cannot be filtered on the same way.
export const matchPair = (query) => {
    if (typeof query !== 'string') return null;
    const mm = query.match(QUERY);
    if (!mm) return null;
    const pair = PAIR_BY_HOST.get(mm[1]);
    if (!pair) return null;
    const matchers = parseMatchers(mm[2]);
    if (!matchers) return null;
    const carry = new Set([...(pair.carry || []), ...IDENTITY_LABELS]);
    const hostOnly = pair.hostOnly || {};
    const require = pair.require || {};
    const hostMatchers = [];
    const cgroupMatchers = [];
    const seen = new Set();
    for (const matcher of matchers) {
        const { label, op, value } = matcher;
        if (label === '__name__') return null;
        seen.add(label);
        const allowed = hostOnly[label] || require[label];
        if (allowed) {
            // One value of the label: a regex or a negation may mix in
            // values with no cgroup counterpart, or both directions.
            if (op !== '=' || !allowed.includes(unquote(value))) return null;
            hostMatchers.push(matcher);
            if (require[label]) cgroupMatchers.push(matcher);
        } else if (carry.has(label)) {
            hostMatchers.push(matcher);
            cgroupMatchers.push(matcher);
        } else {
            return null;
        }
    }
    for (const label of [...Object.keys(hostOnly), ...Object.keys(require)]) {
        if (!seen.has(label)) return null;
    }
    return { pair, hostMatchers, cgroupMatchers };
};

const selector = (metric, matchers) => (matchers.length === 0
    ? metric
    : `${metric}{${matchers.map((x) => `${x.label}${x.op}${x.value}`).join(', ')}}`);

// A range in seconds as a PromQL duration, in whole milliseconds.
export const promDuration = (seconds) => `${Math.max(1, Math.round(seconds * 1000))}ms`;

// How many subquery steps a range is cut into at most, and the fraction of
// the sampling interval a step need not be finer than.
export const SUBQUERY_POINTS = 10000;
export const INTERVAL_FRACTION = 10;

// The subquery step, in whole milliseconds, for a range of `seconds` over a
// recording sampled every `interval` seconds: the range over
// SUBQUERY_POINTS, but no finer than a tenth of the interval.
//
// The subquery's steps fall on multiples of the step, not on the range's
// ends, so each end of the range is read up to one step off, and a series
// that ends inside the range can lose up to one step at its end: short
// steps keep that small (a 31 s zoom of a 1 s recording read 1.4% low at a
// 1 s step and 0.1% at 100 ms). Within a series' rows the engine
// interpolates, so the step need not be a multiple of the sampling interval,
// nor as long: a step of 1 s over rows 10 s apart reads them exactly. Across
// a stretch with no rows (more than about two intervals) the engine has no
// value at the steps inside it on either side, as the chart draws no line
// there. The metric engine refuses a subquery of more than 100,000 steps per
// series; SUBQUERY_POINTS keeps ten times below that and the cost of the
// longest range bounded (200 cgroups over 2 h at 10,000 steps: 50 ms in a
// release build).
export const subqueryStep = (seconds, interval) => {
    const iv = Number.isFinite(interval) && interval > 0 ? interval : 1;
    const step = Math.max(seconds / SUBQUERY_POINTS, iv / INTERVAL_FRACTION);
    return Math.max(1, Math.ceil(step * 1000)) / 1000;
};

// The sum, over every step of the subquery's range, of each series' increase
// across that step: what it counted over the range, including a series that
// ended inside it.
const countedOver = (sel, range, step) => {
    const s = promDuration(step);
    return `sum_over_time(increase(${sel}[${s}])[${promDuration(range)}:${s}])`;
};

// The two queries for a match over [start, end] (Unix seconds) of a
// recording sampled every `interval` seconds, each to be evaluated at `end`
// alone: what the host counted over the range, and what each cgroup did, by
// name and slot id (two cgroups can share a name). Both sides use the same
// step, so their ends are read alike.
export const contributorQueries = (match, start, end, interval) => {
    const range = end - start;
    const step = subqueryStep(range, interval);
    return {
        host: `sum(${countedOver(selector(match.pair.host, match.hostMatchers), range, step)})`,
        cgroups: `sum by (name, id) (${countedOver(selector(match.pair.cgroup, match.cgroupMatchers), range, step)})`,
        step,
    };
};

// The probe for a match over the drawn range [start, end]: how many
// per-cgroup series counted over it, evaluated at `end` alone. The same
// subquery as the cgroups' (`contributorQueries`), so it finds what the
// panel would read, and a count, so the answer is one number however many
// cgroups there are.
export const probeQuery = (match, start, end, interval) => {
    const range = end - start;
    const step = subqueryStep(range, interval);
    return `count(${countedOver(selector(match.pair.cgroup, match.cgroupMatchers), range, step)})`;
};

// Whether a probe's answer found any per-cgroup series.
export const probeFound = (result) => (result?.data?.result || [])
    .some((series) => (series.values || []).some(([, v]) => Number(v) > 0));

// The value of a series at the one instant it was asked for.
const lastValue = (series) => {
    const values = series?.values;
    if (!Array.isArray(values) || values.length === 0) return null;
    const v = Number(values[values.length - 1][1]);
    return Number.isFinite(v) ? v : null;
};

export const TOP = 10;

// The table for a host result and a cgroup result (PromQL matrix results):
// `{ host, total, rows, rest, unaccounted, cgroups, idle }`. `rows` are the
// `top` largest cgroups, largest first (ties by name, then id), each
// `{ name, id, value, share }`; `rest` the remaining cgroups that counted
// anything, `{ count, value, share }`, or null; `idle` how many counted
// nothing over the range; `cgroups` how many were read; `total` the sum over every cgroup; `unaccounted` host − total
// (negative when the cgroups exceed the host), with its share. A share is of
// the host's value, null when the host's value is not positive. `host` is
// null when the host has no value.
export const contributorTable = (hostResult, cgroupResult, top = TOP) => {
    const hostSeries = hostResult?.data?.result || [];
    const host = hostSeries.length > 0 ? lastValue(hostSeries[0]) : null;
    const share = (v) => (host != null && host > 0 ? v / host : null);
    const all = [];
    for (const series of cgroupResult?.data?.result || []) {
        const value = lastValue(series);
        if (value == null) continue;
        all.push({
            name: series.metric?.name ?? null,
            id: series.metric?.id ?? null,
            value,
        });
    }
    all.sort((a, b) => b.value - a.value
        || String(a.name ?? '').localeCompare(String(b.name ?? ''))
        || String(a.id ?? '').localeCompare(String(b.id ?? ''), undefined, { numeric: true }));
    const total = all.reduce((s, r) => s + r.value, 0);
    // A cgroup that counted nothing over the range is not a row.
    const counted = all.filter((r) => r.value !== 0);
    const rows = counted.slice(0, top).map((r) => ({ ...r, share: share(r.value) }));
    const others = counted.slice(top);
    const restValue = others.reduce((s, r) => s + r.value, 0);
    const rest = others.length > 0
        ? { count: others.length, value: restValue, share: share(restValue) }
        : null;
    const unaccounted = host == null ? null : { value: host - total, share: share(host - total) };
    return { host, total, rows, rest, unaccounted, cgroups: all.length, idle: all.length - counted.length };
};

// A value in the pair's unit: a time in s/ms/µs/ns, bytes in binary
// multiples, anything else with k/M/G/T.
export const formatAmount = (v, unit) => {
    if (v == null || !Number.isFinite(v)) return '–';
    const sign = v < 0 ? '-' : '';
    const a = Math.abs(v);
    const sig = (x) => String(Number(x.toPrecision(3)));
    if (unit === 'nanoseconds') {
        if (a >= 1e9) return `${sign}${sig(a / 1e9)} s`;
        if (a >= 1e6) return `${sign}${sig(a / 1e6)} ms`;
        if (a >= 1e3) return `${sign}${sig(a / 1e3)} µs`;
        return `${sign}${sig(a)} ns`;
    }
    if (unit === 'bytes') {
        const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
        let x = a;
        let i = 0;
        while (x >= 1024 && i < units.length - 1) { x /= 1024; i++; }
        return `${sign}${sig(x)} ${units[i]}`;
    }
    const units = ['', 'k', 'M', 'G', 'T'];
    let x = a;
    let i = 0;
    while (x >= 1000 && i < units.length - 1) { x /= 1000; i++; }
    const suffix = unit ? ` ${unit}` : '';
    return `${sign}${i === 0 ? sig(x) : `${sig(x)}${units[i]}`}${suffix}`;
};

export const formatShare = (s) => {
    if (s == null || !Number.isFinite(s)) return '–';
    const pct = s * 100;
    if (pct !== 0 && Math.abs(pct) < 0.1) return pct < 0 ? '>-0.1%' : '<0.1%';
    return `${Number(pct.toFixed(1))}%`;
};

// What the panel says under its table about the part no cgroup accounts for.
export const unaccountedText = (table, pair) => {
    if (!table.unaccounted) return 'The host has no value over this range.';
    const { value, share } = table.unaccounted;
    const amount = formatAmount(Math.abs(value), pair.unit);
    const pct = share == null ? '' : ` (${formatShare(Math.abs(share))} of the host's value)`;
    if (value > 0) {
        return `No cgroup accounts for ${amount}${pct}. It can be counted in cgroups the agent had `
            + 'no name for yet, in cgroups with an id of 4096 or above, or lost when a removed '
            + 'cgroup\'s slot was reused.';
    }
    if (value < 0) {
        const why = pair.lags
            ? 'The cgroups are charged at each context switch, after the host\'s counter has counted, '
                + 'so over a short range they can exceed it.'
            : 'The two sides can be read at slightly different instants.';
        return `The cgroups exceed the host by ${amount}${pct}. ${why}`;
    }
    return 'The cgroups account for all of the host\'s value.';
};

// The request state of one panel: `probe(params)` once for whether the
// recording has per-cgroup data over the chart's range; `update(open,
// params)` on each redraw, fetching the two queries while open whenever the
// range changes. `query(q, start, end, step, signal, scope, rateMode)`
// resolves to the PromQL result of a range query (start = end: one
// instant; rateMode 'grid' unless 'raw' is given).
// How long after a failed probe the same probe may be sent again.
export const PROBE_RETRY_MS = 10000;

// The request state of one panel: `probe(match, params)` on each redraw,
// for whether the recording has per-cgroup data over the chart's drawn
// range (sent again only when the match or range changes, or a failed probe
// is PROBE_RETRY_MS old); `update(open, params)` on each redraw, fetching
// the two queries while open whenever the range changes. `query(q, start,
// end, step, signal, scope)` resolves to the PromQL result of a range query
// (start = end: one instant). `now()` is the clock, in milliseconds.
export class ContributorRequests {
    constructor(query, now = () => Date.now()) {
        this.query = query;
        this.now = now;
        this.match = null;
        this.probeKey = null;
        this.probeFailedAt = null;
        this.available = undefined;
        this.key = null;
        this.status = 'idle';
        this.data = null;
        this.error = null;
        this.range = null;
        this.queries = null;
        this.controller = null;
    }

    // `match` from matchPair; `params` `{ start, end, scope, interval }`,
    // the drawn range. Sets `available` once the probe answers: true when
    // it found per-cgroup series, false when it found none; it stays
    // undefined while the probe runs and after it failed.
    probe(match, params, onDone = () => {}) {
        if (!match || !params) {
            // Nothing to offer: forget the last probe and table, so that
            // the same match coming back asks again.
            if (this.controller) this.controller.abort();
            this.match = match;
            this.available = match ? undefined : false;
            this.probeKey = null;
            this.probeFailedAt = null;
            this.key = null;
            this.status = 'idle';
            this.data = null;
            return;
        }
        const key = JSON.stringify([match.pair.host, match.hostMatchers, params.start, params.end,
            params.scope, params.interval]);
        if (key === this.probeKey) {
            const failed = this.probeFailedAt;
            if (failed == null || this.now() - failed < PROBE_RETRY_MS) return;
        }
        this.probeKey = key;
        this.probeFailedAt = null;
        this.match = match;
        this.available = undefined;
        const q = probeQuery(match, params.start, params.end, params.interval);
        Promise.resolve()
            .then(() => this.query(q, params.end, params.end, 1, undefined, params.scope))
            .then((res) => {
                if (this.probeKey !== key) return;
                if (res?.status !== 'success') throw new Error(res?.error || 'no answer');
                this.available = probeFound(res);
            })
            .catch(() => {
                if (this.probeKey === key) this.probeFailedAt = this.now();
            })
            .finally(() => { if (this.probeKey === key) onDone(); });
    }

    // `open`: whether the panel is open; `inView` `{ start, end, scope,
    // interval }`, the range in view.
    update(open, inView, onDone = () => {}) {
        if (!open || !this.match || !inView) {
            if (!open && this.status === 'error') {
                this.key = null;
                this.status = 'idle';
            }
            return;
        }
        const key = JSON.stringify([this.match.pair.host, this.match.hostMatchers, inView.start, inView.end,
            inView.scope, inView.interval]);
        if (key === this.key) return;
        this.key = key;
        if (this.controller) this.controller.abort();
        const controller = typeof AbortController !== 'undefined' ? new AbortController() : null;
        this.controller = controller;
        this.status = 'loading';
        const queries = contributorQueries(this.match, inView.start, inView.end, inView.interval);
        const signal = controller?.signal;
        Promise.all([
            this.query(queries.host, inView.end, inView.end, 1, signal, inView.scope),
            this.query(queries.cgroups, inView.end, inView.end, 1, signal, inView.scope),
        ]).then(([hostRes, cgroupRes]) => {
            if (this.key !== key) return;
            const failed = [hostRes, cgroupRes].find((r) => r?.status !== 'success');
            if (failed) {
                this.status = 'error';
                this.error = failed?.error || 'no answer';
                return;
            }
            const table = contributorTable(hostRes, cgroupRes);
            this.status = table.cgroups === 0 ? 'nodata' : 'ok';
            this.data = table;
            this.range = { start: inView.start, end: inView.end };
            this.queries = queries;
            this.error = null;
        }, (e) => {
            if (this.key !== key || e?.name === 'AbortError') return;
            this.status = 'error';
            this.error = e?.message || String(e);
        }).finally(() => { if (this.key === key) onDone(); });
    }

    abort() {
        if (this.controller) this.controller.abort();
        this.key = null;
        this.probeKey = null;
    }
}

const cgroupLabel = (r) => (r.name ? r.name : '(no name)');

// attrs: { open, onToggle(open), requests: ContributorRequests, params:
// `{ start, end, scope, interval }` of the range in view, recording: a line naming the
// recording the values come from, or null }. Renders nothing until the
// probe found per-cgroup data.
export const ContributorPanel = {
    view(vnode) {
        const { open, onToggle, requests, params, recording } = vnode.attrs;
        if (requests.available !== true) return null;
        requests.update(open, params, () => m.redraw());
        const header = m('button.contributors-toggle', {
            'aria-expanded': open ? 'true' : 'false',
            onclick: () => onToggle(!open),
        }, `${open ? '▾' : '▸'} Top cgroups`);
        if (!open) return m('section.contributors-panel.closed', header);
        const pair = requests.match.pair;
        let body;
        if (requests.status === 'nodata') {
            body = m('p.contributors-note', 'The recording has no per-cgroup data in the range in view.');
        } else if (requests.status === 'error') {
            body = m('p.contributors-error', `The cgroups could not be read: ${requests.error}`);
        } else if (requests.status !== 'ok' || !requests.data) {
            body = m('p.contributors-note', 'Reading…');
        } else {
            const t = requests.data;
            const seconds = requests.range.end - requests.range.start;
            const row = (cls, name, id, value, shareValue) => m(`tr${cls}`, [
                m('td.cgroup', name), m('td.num', id ?? ''),
                m('td.num', formatAmount(value, pair.unit)),
                m('td.num', formatShare(shareValue)),
            ]);
            body = [
                m('p.contributors-note',
                    `${pair.cgroup} by cgroup, against ${pair.host}, over the `
                    + `${formatSeconds(seconds)} in view (to ${formatInstant(requests.range.end)}). `
                    + 'Largest first; a share is of the host\'s value.'
                    + (t.idle > 0 ? ` ${t.idle} more cgroup${t.idle === 1 ? '' : 's'} counted nothing.` : '')),
                m('table.contributors-table', [
                    m('thead', m('tr', [
                        m('th', 'Cgroup'),
                        ...['Id', 'Over the range', 'Share'].map((h) => m('th.num', h)),
                    ])),
                    m('tbody', [
                        ...t.rows.map((r) => row('', cgroupLabel(r), r.id, r.value, r.share)),
                        t.rest && row('.rest', `${t.rest.count} other cgroup${t.rest.count === 1 ? '' : 's'}`,
                            null, t.rest.value, t.rest.share),
                        t.unaccounted && row('.unaccounted',
                            t.unaccounted.value < 0 ? 'Cgroups exceed host by' : 'No cgroup',
                            null, Math.abs(t.unaccounted.value),
                            t.unaccounted.share == null ? null : Math.abs(t.unaccounted.share)),
                        t.host != null && row('.host', `Host (${pair.host})`, null, t.host, t.host > 0 ? 1 : null),
                    ]),
                ]),
                m('p.contributors-unaccounted', unaccountedText(t, pair)),
            ];
        }
        return m('section.contributors-panel.open', [
            header,
            recording && m('p.contributors-recording', recording),
            body,
        ]);
    },
};

// A range length in words: `5m`, `90s`, `1h30m`.
const formatSeconds = (s) => {
    const total = Math.round(s);
    if (total < 60) return `${Number(s.toPrecision(3))}s`;
    const h = Math.floor(total / 3600);
    const mnt = Math.floor((total % 3600) / 60);
    const sec = total % 60;
    return [h && `${h}h`, mnt && `${mnt}m`, sec && `${sec}s`].filter(Boolean).join('');
};
