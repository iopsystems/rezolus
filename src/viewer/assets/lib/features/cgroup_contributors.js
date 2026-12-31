// The expanded chart's Top cgroups panel: for a chart of a host-wide counter
// that has a per-cgroup counterpart, which cgroups make up its value over the
// range in view, each one's share of the host's value, and the part no
// cgroup accounts for.
//
// Offered only when the chart's query is a plain sum of one host counter in
// CGROUP_PAIRS (`matchPair`) and the recording has that pair's per-cgroup
// series over the chart's range: one probe, sent when the view opens, a
// coarse range query of their sum over the drawn range (`probeQuery`),
// which also says where the data end. Open, it sends two instant queries
// at the end of the range in view (`contributorQueries`; that end moved back
// to the data's when it reaches past them, `clampToData`): the host's
// increase over the range, and each cgroup's. All three go through the
// range query API, which the server and the WASM viewer both answer, so no
// backend has its own code for this panel.

// A pair of a host-wide counter and its per-cgroup counter whose sum over
// cgroups should equal the host's value (see the BPF programs each `note`
// names). Every pair charges an event to one cgroup, the task's cpu
// controller task group, never also to its ancestors, so nested cgroups are
// not counted twice; the root cgroup is recorded as `/`. What no cgroup
// accounts for is tasks with no task group, cgroups whose id is past the
// sampler's MAX_CGROUPS (4096), and counts lost when a removed cgroup's slot
// is reused.
//
// `carry`: labels a host matcher may name; the matcher is sent to both
// sides. `hostOnly`: a label the host must be filtered on (to one of the
// listed values) and the cgroup side does not have. Any other label on the
// host side means the cgroup side cannot be filtered the same way, and the
// chart is not offered the table. `unit` is the counters' unit.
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
        require: { wait: ['space', 'force'] }, unit: 'nanoseconds',
        note: 'xfs/linux/log: as xfs_log_waits.',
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

// The two queries for a match over [start, end] (Unix seconds), each to be
// evaluated at `end` alone: the host's increase over the range, and each
// cgroup's, by name and slot id (two cgroups can share a name).
export const contributorQueries = (match, start, end) => {
    const range = promDuration(end - start);
    return {
        host: `sum(increase(${selector(match.pair.host, match.hostMatchers)}[${range}]))`,
        cgroups: `sum by (name, id) (increase(${selector(match.pair.cgroup, match.cgroupMatchers)}[${range}]))`,
    };
};

// How many points the probe reads over the drawn range, and the shortest
// window each reads over (a sampler can read every few seconds).
export const PROBE_POINTS = 100;
export const PROBE_MIN_WINDOW = 60;

// The probe for a match over [start, end]: the sum over cgroups of their
// increase over a window ending at each of PROBE_POINTS instants, to tell
// whether the recording has per-cgroup series in the range, and up to
// when (`probeEnd`). Sent on the grid, and again in raw mode when the grid
// finds nothing.
export const probeQuery = (match, start, end) => {
    const step = Math.max((end - start) / PROBE_POINTS, 0.001);
    const window = Math.max(step, PROBE_MIN_WINDOW);
    return {
        query: `sum(increase(${selector(match.pair.cgroup, match.cgroupMatchers)}[${promDuration(window)}]))`,
        start,
        end,
        step,
    };
};

// The last instant the probe's answer has a value at, or null.
export const probeEnd = (result) => {
    let last = null;
    for (const series of result?.data?.result || []) {
        for (const [t, v] of series.values || []) {
            if (Number.isFinite(Number(v)) && (last == null || Number(t) > last)) last = Number(t);
        }
    }
    return last;
};

// `params` (`{ start, end, ... }`) with its end moved back to `dataEnd`, the
// probe's last point, when it reaches past it by more than a probe step:
// in a combined view of recordings taken at different times the range in
// view spans them all, and a query evaluated past the last row of the
// chart's recording finds nothing. `clamped` says it was moved; null when
// the range lies wholly after the data.
export const clampToData = (params, dataEnd, step) => {
    if (!params || dataEnd == null || !(params.end > dataEnd + step)) return params;
    if (!(dataEnd > params.start)) return null;
    return { ...params, end: dataEnd, clamped: true };
};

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
        return `No cgroup accounts for ${amount}${pct}: tasks in no cgroup, cgroups past the `
            + 'sampler\'s limit of 4096, and counts lost when a removed cgroup\'s slot was reused.';
    }
    if (value < 0) {
        const why = pair.lags
            ? 'The cgroups are charged at each context switch, after the host\'s counter has counted, '
                + 'so over a short range they can exceed it.'
            : 'The two sides are read at slightly different instants.';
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
export class ContributorRequests {
    constructor(query) {
        this.query = query;
        this.match = null;
        this.probeKey = null;
        this.available = undefined;
        this.dataEnd = null;
        this.probeStep = 0;
        this.key = null;
        this.status = 'idle';
        this.data = null;
        this.error = null;
        this.range = null;
        this.controller = null;
    }

    // `match` from matchPair; `params` `{ start, end, scope }`, the drawn
    // range. Sets `available` and `dataEnd` once the probe answers.
    probe(match, params, onDone = () => {}) {
        if (!match || !params) {
            this.match = match;
            this.available = match ? undefined : false;
            return;
        }
        const key = JSON.stringify([match.pair.host, match.cgroupMatchers, params.start, params.end, params.scope]);
        if (key === this.probeKey) return;
        this.probeKey = key;
        this.match = match;
        this.available = undefined;
        this.dataEnd = null;
        const p = probeQuery(match, params.start, params.end);
        this.probeStep = p.step;
        const ask = (mode) => this.query(p.query, p.start, p.end, p.step, undefined, params.scope, mode)
            .then((res) => (res?.status === 'success' ? probeEnd(res) : null));
        Promise.resolve()
            // On the grid first. A recording shorter than a probe step can
            // fall between two grid points (an instant past its last row
            // reads nothing), so then once more in raw mode, a point at
            // each of its samples.
            .then(() => ask('grid'))
            .then((end) => (end != null || this.probeKey !== key ? end : ask('raw')))
            .then((end) => {
                if (this.probeKey !== key) return;
                this.available = end != null;
                this.dataEnd = end;
            }, () => {
                if (this.probeKey === key) this.available = false;
            })
            .finally(() => { if (this.probeKey === key) onDone(); });
    }

    update(open, inView, onDone = () => {}) {
        const params = inView && clampToData(inView, this.dataEnd, this.probeStep || 0);
        if (inView && !params) {
            this.status = 'nodata';
            this.key = null;
            return;
        }
        if (!open || !this.match || !params) {
            if (!open && this.status === 'error') {
                this.key = null;
                this.status = 'idle';
            }
            return;
        }
        const key = JSON.stringify([this.match.pair.host, this.match.hostMatchers, params.start, params.end, params.scope]);
        if (key === this.key) return;
        this.key = key;
        if (this.controller) this.controller.abort();
        const controller = typeof AbortController !== 'undefined' ? new AbortController() : null;
        this.controller = controller;
        this.status = 'loading';
        const queries = contributorQueries(this.match, params.start, params.end);
        const signal = controller?.signal;
        Promise.all([
            this.query(queries.host, params.end, params.end, 1, signal, params.scope),
            this.query(queries.cgroups, params.end, params.end, 1, signal, params.scope),
        ]).then(([hostRes, cgroupRes]) => {
            if (this.key !== key) return;
            const failed = [hostRes, cgroupRes].find((r) => r?.status !== 'success');
            if (failed) {
                this.status = 'error';
                this.error = failed?.error || 'no answer';
                return;
            }
            this.status = 'ok';
            this.data = contributorTable(hostRes, cgroupRes);
            this.range = { start: params.start, end: params.end, clamped: !!params.clamped };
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
// `{ start, end, scope }` of the range in view, recording: a line naming the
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
                    + `${formatSeconds(seconds)} ${requests.range.clamped ? 'of this recording ' : ''}in view `
                    + `(to ${new Date(requests.range.end * 1000).toISOString()}). `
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
