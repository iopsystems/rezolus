import { test } from 'node:test';
import assert from 'node:assert/strict';

globalThis.document = globalThis.document || {
    documentElement: { getAttribute: () => null },
    createElement: () => ({ style: {}, setAttribute() {}, appendChild() {}, addEventListener() {} }),
    addEventListener() {},
    removeEventListener() {},
};
globalThis.getComputedStyle = globalThis.getComputedStyle || (() => ({ getPropertyValue: () => '' }));

const { getTooltipFormatter } = await import('../src/viewer/assets/lib/charts/base.js');

// Series names are unique tokens so they can be located in the HTML.
const row = (name, v1, v2) => ({
    seriesName: name,
    marker: '',
    value: [1700000000000, v1, v2 === undefined ? null : v2],
});

function order(rows, { pinned, style } = {}) {
    const fmt = getTooltipFormatter(String, pinned ? new Set(pinned) : null, {}, style);
    const html = fmt(rows);
    return rows
        .map(r => r.seriesName)
        .map(n => [n, html.indexOf(`>${n}</span>`)])
        .sort((a, b) => a[1] - b[1])
        .map(x => {
            assert.ok(x[1] >= 0, `${x[0]} missing from tooltip`);
            return x[0];
        });
}

test('(a) unpinned line series sort by value, descending', () => {
    assert.deepEqual(order([row('a', 1), row('b', 5), row('c', 3)]), ['b', 'c', 'a']);
});

test('(b) id= series sort by value, not id', () => {
    const rows = [row('id=0', 2), row('id=1', 9), row('id=2', 1), row('id=3', 5)];
    assert.deepEqual(order(rows), ['id=1', 'id=3', 'id=0', 'id=2']);
});

test('(c) a pinned series with the smallest value stays first', () => {
    const rows = [row('a', 10), row('b', 1), row('c', 5)];
    assert.deepEqual(order(rows, { pinned: ['b'] }), ['b', 'a', 'c']);
});

test('(d) null and NaN go last, below -Infinity', () => {
    const rows = [row('nul', null), row('nan', NaN), row('neg', -Infinity), row('fin', -5)];
    const got = order(rows);
    assert.deepEqual(got.slice(0, 2), ['fin', 'neg']);
    assert.deepEqual(got.slice(2).sort(), ['nan', 'nul']);
});

// 5.x builds no row of this shape (metriken-charts uses it for a ±Infinity
// gap); the test pins the comparator's use of value[2] when value[1] is null.
test('(e) a line row with value[1] null and value[2] Infinity sorts first', () => {
    const rows = [row('a', 100), row('inf', null, Infinity), row('b', 50)];
    assert.deepEqual(order(rows), ['inf', 'a', 'b']);
});

test('(f) a clamped scatter row with a larger value[2] sorts first', () => {
    // Names are chosen so name order (descending) differs from value order.
    const rows = [row('b', 10), row('a', 1, 500), row('c', 15)];
    assert.deepEqual(order(rows, { style: 'scatter' }), ['a', 'c', 'b']);
});

test('(f2) clamped line rows sort by their raw value', () => {
    // Both rows clamp to 100; name order alone would put 'lo' above 'hi'.
    const rows = [row('hi', 100, 5000), row('lo', 100, 200), row('mid', 50)];
    assert.deepEqual(order(rows), ['hi', 'lo', 'mid']);
});

test('(f3) two-element rows, as decimated charts emit them, sort by value[1]', () => {
    const two = (name, v) => ({ seriesName: name, marker: '', value: [1700000000000, v] });
    // Names are chosen so name order (descending) differs from value order.
    assert.deepEqual(order([two('b', 10), two('a', 50)]), ['a', 'b']);
    assert.deepEqual(order([two('a', 10), row('b', 1, 30), two('c', 20)]), ['b', 'c', 'a']);
});

test('(g) equal values keep name order', () => {
    // Descending name order for plain names, ascending numeric for id=.
    assert.deepEqual(order([row('a', 1), row('c', 1), row('b', 1)]), ['c', 'b', 'a']);
    assert.deepEqual(order([row('id=10', 1), row('id=2', 1), row('id=1', 1)]), ['id=1', 'id=2', 'id=10']);
});
