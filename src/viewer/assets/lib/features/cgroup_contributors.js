// The expanded chart's Top cgroups panel: for a chart of a host-wide counter
// that has a per-cgroup counterpart, which cgroups make up its value over the
// range in view, each one's share of the host's value, and the part no
// cgroup accounts for.
//
// Offered only when the chart's query is a plain sum of one host counter in
// CGROUP_PAIRS (`matchPair`) and the recording has that pair's per-cgroup
// series. Where the page's metric catalog covers just the chart's recording
// (a single recording, or the baseline of a comparison, which the expanded
// chart draws), the catalog decides, and no query is sent until the panel
// opens. In a combined view of several recordings the catalog covers them
// all, so one probe, an instant query that counts the chart's recording's
// per-cgroup series over its drawn range (`probeQuery`), decides. Open, the
// panel sends two instant queries at the end of the range in view
// (`contributorQueries`): what the host counted over the range, and what
// each cgroup did. Each is a subquery that sums the increase over every step
// of the range (`subqueryStep`). A series' increase runs from its first
// sample to its last, so what a cgroup counted before its first sample or
// after its last is in the host's value and in no cgroup's; a cgroup also
// loses what it counted after the last step at or before its last sample,
// which is less than one step, and a cgroup whose samples all fall between
// two steps is not counted. The panel lists these with the step. A range reaching past the end of the data reads the part
// the data cover, to within one sampling interval. Everything goes through
// the range query and metric catalog APIs, which the server and the WASM
// viewer both answer, so no backend has its own code for this panel.

import { formatInstant } from './fidelity_panel.js';

// A pair of a host-wide counter and its per-cgroup counter whose sum over
// cgroups should equal the host's value (see the BPF programs each `note`
// names). Each task's events are charged to one cgroup, the task's cpu
// controller task group, never also to its ancestors, so nested cgroups are
// not counted twice; the root cgroup is recorded as `/`. The host's CPU usage
// also has softirq time on an idle CPU (`softirq_exit` adds it to the
// host's system time when the current pid is 0), which no cgroup is charged
// (`hostOnlyTime`). What else no cgroup accounts for (`unaccountedNote`):
// for cycles and instructions, what a task has counted since its CPU last
// switched tasks (`lags`); what a cgroup counted before its first sample or
// after its last, or after the last subquery step before its last sample
// (`subqueryStep`); in a recording from an agent that did not publish or
// count it, what tasks counted in a scheduler autogroup (a session in the
// root CPU cgroup, while kernel.sched_autogroup_enabled is 1), whose id is 0
// (the current agent names that slot `autogroups`, one row for every
// autogroup; agents before 5.18 published it with no name, a "(no name)"
// row, and every earlier agent left it out of
// cgroup_cpu_usage_exited_tasks); counts in a cgroup the agent had no name
// for yet (agents from 5.18 on do not publish a slot with no name by
// default; earlier ones did, and it is a "(no name)" row), in cgroups whose
// id is past the sampler's MAX_CGROUPS (4096), and counts lost when a
// removed cgroup's slot was reused.
//
// `hostOnlyTime`: a part of the host's value no cgroup is charged, `{ text,
// label, value }`: it is in the host's series whose `label` is `value`
// alone, so a chart filtered to other values is not told of it.
//
// `carry`: labels a host matcher may name; the matcher is sent to both
// sides. `hostOnly`: a label the host must be filtered on (to one of the
// listed values) and the cgroup side does not have. `require`: a label the
// host must be filtered on (to one of the listed values), sent to both
// sides. Any other label on the host side means the cgroup side cannot be
// filtered the same way, and the chart is not offered the table. `unit` is
// the counters' unit. `lags`: the cgroup side is charged at a context
// switch, after the host's counter has counted.
export const CGROUP_PAIRS = [
    {
        host: 'cpu_usage', cgroup: 'cgroup_cpu_usage', carry: ['state'],
        unit: 'nanoseconds',
        hostOnlyTime: {
            text: 'softirq time on an idle CPU, which the host counts as system time and charges to no cgroup',
            label: 'state',
            value: 'system',
        },
        note: 'cpu/linux/usage: both sides take the same utime/stime delta in cpuacct_account_field; softirq_exit adds softirq time on an idle CPU (pid 0) to the host\'s system time alone.',
    },
    {
        host: 'cpu_usage_exited_tasks', cgroup: 'cgroup_cpu_usage_exited_tasks',
        unit: 'nanoseconds',
        note: 'cpu/linux/usage: both are folded from one task_cpu_usage value at exit; id 0 (every scheduler autogroup) is counted on the cgroup side too, as `autogroups`.',
    },
    {
        host: 'cpu_cycles', cgroup: 'cgroup_cpu_cycles', lags: true,
        note: 'cpu/linux/perf: credit charges the counter\'s advance since the CPU\'s last switch to the task switched out, so over a short range the cgroups lag or exceed the host; a switch whose read failed charges nothing.',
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

// A matcher's quoted value, or null when it is not a JSON string (PromQL
// accepts escapes such as `\x74` that JSON does not): a value this cannot
// read is not one of a pair's allowed values.
const unquote = (s) => {
    try {
        return JSON.parse(s);
    } catch {
        return null;
    }
};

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

// A range in seconds as a PromQL duration, in whole milliseconds. PromQL's
// parser reads each number of a duration as 32 bits, so a range of 2^32 ms
// (49.7 days) or more is written in seconds and milliseconds.
export const promDuration = (seconds) => {
    const ms = Math.max(1, Math.round(seconds * 1000));
    if (ms < 2 ** 32) return `${ms}ms`;
    const rest = ms % 1000;
    return `${Math.floor(ms / 1000)}s${rest ? `${rest}ms` : ''}`;
};

// How many subquery steps a range is cut into at most, the fraction of the
// sampling interval a step need not be finer than, and how many steps a
// range is cut into at least.
export const SUBQUERY_POINTS = 10000;
export const INTERVAL_FRACTION = 10;
export const MIN_SUBQUERY_POINTS = 10;

// The subquery step, in whole milliseconds, for a range of `seconds` over a
// recording sampled every `interval` seconds: the range over
// SUBQUERY_POINTS, but no finer than a tenth of the interval, and no longer
// than the range over MIN_SUBQUERY_POINTS (a step longer than the range
// would read nothing: a 5 s zoom of rows 60 s apart).
//
// The subquery's steps fall on multiples of the step, not on the range's
// ends, so each end of the range is read up to one step off. A series that
// ends inside the range loses what it counted after the last step at or
// before its last sample, which is less than one step, and a series whose
// samples all fall between two steps is not counted. What a cgroup counted
// before its first sample or after its last is lost at any step. A short range has a
// short step and loses little (a 31 s zoom of a 1 s recording read 1.4% low
// at a 1 s step and 0.1% at 100 ms); over a long range the step is long (8.64
// s over a day), and many short-lived cgroups each lose up to that much
// (with one 6 s job a minute, each in its own cgroup, about two thirds of the
// host's value over a day). Within a series' rows the engine interpolates,
// so the step need not be a multiple of the sampling interval, nor as long:
// a step of 1 s over rows 10 s apart reads them exactly. Across a stretch
// with no rows (more than about two intervals) the engine has no value at
// the steps inside it on either side, as the chart draws no line there. The
// metric engine refuses a subquery of more than 100,000 steps per series;
// SUBQUERY_POINTS keeps ten times below that and the cost of the longest
// range bounded (200 cgroups over 2 h at 10,000 steps: 50 ms in a release
// build). The exact count of a series that ends inside a step needs the
// engine's `increase` to count up to the last sample inside its window.
export const subqueryStep = (seconds, interval) => {
    const iv = Number.isFinite(interval) && interval > 0 ? interval : 1;
    const step = Math.max(seconds / SUBQUERY_POINTS, iv / INTERVAL_FRACTION);
    const capMs = Math.max(1, Math.floor((seconds * 1000) / MIN_SUBQUERY_POINTS));
    return Math.min(capMs, Math.max(1, Math.ceil(step * 1000))) / 1000;
};

// The sum, over every step of the subquery's range, of each series' increase
// across that step: what it counted over the range, less what a series
// that ended inside it counted after the last step before its end.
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

// A subquery step for a reader: `500 ms`, `8.64 s`, `1m 30s`.
export const formatStep = (seconds) => {
    if (!Number.isFinite(seconds) || seconds <= 0) return '–';
    if (seconds < 1) return `${Number((seconds * 1000).toPrecision(3))} ms`;
    if (seconds < 60) return `${Number(seconds.toPrecision(3))} s`;
    const total = Math.round(seconds);
    const mnt = Math.floor(total / 60);
    const sec = total % 60;
    return sec ? `${mnt}m ${sec}s` : `${mnt}m`;
};

// Whether a host selector's matchers on `label` can select series whose
// `label` is `value`. A regex this cannot compile is taken to select them.
const selects = (matchers, label, value) => matchers.every((x) => {
    if (x.label !== label) return true;
    const v = unquote(x.value);
    if (v == null) return true;
    if (x.op === '=') return v === value;
    if (x.op === '!=') return v !== value;
    let re;
    try {
        re = new RegExp(`^(?:${v})$`);
    } catch {
        return true;
    }
    return x.op === '=~' ? re.test(value) : !re.test(value);
});

// What the panel says under its table about the part no cgroup accounts
// for: `{ lead, reasons }`, a sentence with the amount and what it can be,
// the reason most likely for the chart first. `step` is the subquery step
// the table was read at, in seconds; `hostMatchers` the host selector's.
export const unaccountedNote = (table, pair, step, hostMatchers = []) => {
    if (!table.unaccounted) return { lead: 'The host has no value over this range.', reasons: [] };
    const { value, share } = table.unaccounted;
    const amount = formatAmount(Math.abs(value), pair.unit);
    const pct = share == null ? '' : ` (${formatShare(Math.abs(share))} of the host's value)`;
    if (value > 0) {
        const reasons = [];
        const extra = pair.hostOnlyTime;
        if (extra && selects(hostMatchers, extra.label, extra.value)) reasons.push(extra.text);
        if (pair.lags) reasons.push('what a task has counted since its CPU last switched tasks');
        reasons.push(
            'what a cgroup counted before its first sample or after its last',
            `what a cgroup counted in the last ${formatStep(step)} before its last sample (the table is `
                + 'read in steps of that length, and a cgroup that lived only between two steps is not counted)',
            'what tasks counted in a scheduler autogroup (a session in the root CPU cgroup, while '
                + 'kernel.sched_autogroup_enabled is 1), in a recording from an agent from 5.18 on that did not publish it; '
                + 'a current agent counts every autogroup in one row, autogroups',
            'counts in cgroups the agent had no name for yet',
            'counts in cgroups with an id of 4096 or above',
            'counts lost when a removed cgroup\'s slot was reused',
        );
        return { lead: `No cgroup accounts for ${amount}${pct}. It can be:`, reasons };
    }
    if (value < 0) {
        const reasons = [];
        if (pair.lags) {
            reasons.push('the cgroups are charged at each context switch, after the host\'s counter has '
                + 'counted, so over a short range they can exceed it');
        }
        reasons.push('the metric engine holds a series\' last rate for up to one sampling interval past its '
            + 'last sample, so a cgroup that exited shortly before the end of the range can be counted '
            + 'for a little longer than it ran',
        'the two sides can be read at slightly different instants');
        return { lead: `The cgroups exceed the host by ${amount}${pct}. It can be that:`, reasons };
    }
    return { lead: 'The cgroups account for all of the host\'s value.', reasons: [] };
};

// How long after a failed probe the same probe may be sent again.
export const PROBE_RETRY_MS = 10000;

// The request state of one panel: `probe(match, params)` on each redraw,
// for whether the recording has the pair's per-cgroup data, and
// `update(open, params)` on each redraw, fetching the two queries while
// open whenever the range changes. `query(q, start, end, step, signal,
// scope)` resolves to the PromQL result of a range query (start = end: one
// instant); `catalog()` to the baseline's metric catalog (`/api/v1/metrics`:
// `{ metrics: [{ name, series_count }] }`), fetched once; `now()` is the
// clock, in milliseconds.
export class ContributorRequests {
    constructor(query, now = () => Date.now(), catalog = null) {
        this.query = query;
        this.now = now;
        this.catalog = catalog;
        this.catalogNames = null;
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

    // The names of the catalog's metrics that have series, fetched on first
    // use and kept; forgotten when the fetch fails, so it is asked again.
    catalogHas(name) {
        if (!this.catalogNames) {
            this.catalogNames = Promise.resolve().then(() => this.catalog()).then((res) => {
                const metrics = res?.metrics;
                if (!Array.isArray(metrics)) throw new Error(res?.error || 'no catalog');
                return new Set(metrics.filter((x) => x.series_count > 0).map((x) => x.name));
            });
            this.catalogNames.catch(() => { this.catalogNames = null; });
        }
        return this.catalogNames.then((names) => names.has(name));
    }

    // `match` from matchPair; `params` `{ start, end, scope, interval,
    // catalog }`, the drawn range. With `catalog` true (the baseline's
    // catalog covers just the chart's recording) and a catalog to ask, the
    // catalog decides whether the per-cgroup metric has series, whatever
    // the range; otherwise a probe counts the per-cgroup series over the
    // drawn range, sent again only when the match or range changes. Either
    // is asked again once a failure is PROBE_RETRY_MS old. Sets `available`
    // once it answers: true when it found per-cgroup series, false when it
    // found none; it stays undefined while it runs and after it failed.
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
        const fromCatalog = !!params.catalog && typeof this.catalog === 'function';
        const key = fromCatalog
            ? JSON.stringify(['catalog', match.pair.host, match.hostMatchers])
            : JSON.stringify([match.pair.host, match.hostMatchers, params.start, params.end,
                params.scope, params.interval]);
        if (key === this.probeKey) {
            const failed = this.probeFailedAt;
            if (failed == null || this.now() - failed < PROBE_RETRY_MS) return;
        }
        this.probeKey = key;
        this.probeFailedAt = null;
        this.match = match;
        this.available = undefined;
        const answer = fromCatalog
            ? () => this.catalogHas(match.pair.cgroup)
            : () => this.query(probeQuery(match, params.start, params.end, params.interval),
                params.end, params.end, 1, undefined, params.scope)
                .then((res) => {
                    if (res?.status !== 'success') throw new Error(res?.error || 'no answer');
                    return probeFound(res);
                });
        Promise.resolve()
            .then(answer)
            .then((found) => {
                if (this.probeKey !== key) return;
                this.available = found;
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

const unaccountedView = ({ lead, reasons }) => m('div.contributors-unaccounted', [
    m('p', lead),
    reasons.length > 0 && m('ul', reasons.map((x) => m('li', x))),
]);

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
                unaccountedView(unaccountedNote(t, pair, requests.queries?.step, requests.match.hostMatchers)),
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
