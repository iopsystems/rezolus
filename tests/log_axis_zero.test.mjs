import { afterEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { readFileSync } from 'node:fs';

// Ported from metriken-charts 0.1.7 (iopsystems/metriken#450).
// iopsystems/metriken#431: on a percentile chart with a log y-axis, a 0 in any
// series (band base, median, dot) made ECharts 5.4 compute the extent [1, 10],
// so every positive value left the plot. The vendored ECharts 6.1.0 leaves the
// 0 out of the extent instead, and returns [1, 10] only when every value is 0,
// so the tests below check the option the chart builds rather than relying on
// the extent ECharts computes. The chart sets the axis min to the decade
// floor of the smallest positive value drawn, draws values of 0 or less at
// that floor marked as clamped (true value in value[2]), and shows a notice
// when it has no positive value. Linear charts build the options they built
// before the change.
const support = await import('./support/percentile_option.mjs');
const { capturedOption, serialise, bandColumns, times, T0, N } = support;

function fakeElement() {
    return {
        classList: { add() {}, remove() {}, toggle() {}, contains: () => false },
        style: {},
        children: [],
        querySelector: () => null,
        querySelectorAll: () => [],
        appendChild: (c) => c,
        insertBefore: (c) => c,
        removeChild() {},
        remove() {},
        addEventListener() {},
        removeEventListener() {},
        setAttribute() {},
        getBoundingClientRect: () => ({ width: 600, height: 300, left: 0, top: 0 }),
        getContext: () => new Proxy({}, { get: () => () => ({ addColorStop() {} }), set: () => true }),
    };
}
globalThis.document.createElement = globalThis.document.createElement || (() => fakeElement());

const echarts = createRequire(import.meta.url)('../src/viewer/assets/lib/charts/echarts.min.js');
echarts.setPlatformAPI({ measureText: (text) => ({ width: text.length * 7 }) });
const { Chart, ChartsState } = await import('../src/viewer/assets/lib/charts/chart.js');
const { configureScatterChart } = await import('../src/viewer/assets/lib/charts/scatter.js');
const { COLORS } = await import('../src/viewer/assets/lib/charts/base.js');
const { createAxisLabelFormatter } = await import('../src/viewer/assets/lib/charts/util/units.js');
const { decadeFloor } = await import('../src/viewer/assets/lib/charts/util/log_axis.js');

const LOG = { unit_system: 'time', log_scale: true };
const at = (i) => (T0 + i) * 1000;

// p50 medians from 1e6 to 1e9, p99 a decade above; every band base is 0.
const P50 = [1e6, 3e6, 1e7, 3e7, 1e8, 3e8, 6e8, 1e9];
const P99 = P50.map((v) => v * 10);
// One median of 0 among positives whose smallest is 3.2e6.
const P50_ONE_ZERO = [5e6, 3.2e6, 0, 8e6, 1e7, 2e7, 4e6, 6e6];

const bandOption = (medians, format = LOG, extra = {}) => capturedOption(configureScatterChart, {
    data: [times(), ...medians],
    format,
    boxplot: bandColumns(medians, extra),
});

const medianLine = (option, name) => option.series.find((s) => s.name === name && !s.stack && !s.silent);

test('decadeFloor maps a value to the power of ten at or below it', () => {
    assert.equal(decadeFloor(1e6), 1e6);
    assert.equal(decadeFloor(999999), 1e5);
    assert.equal(decadeFloor(3.2e6), 1e6);
    assert.equal(decadeFloor(1e-3), 1e-3);
    assert.equal(decadeFloor(0.05), 0.01);
});

test('(a) band bases of 0 with medians in [1e6, 1e9]: the log axis starts at 1e6', () => {
    const { option, chart } = bandOption([P50, P99]);
    assert.equal(option.yAxis.type, 'log');
    assert.equal(option.yAxis.min, 1e6);
    assert.equal(chart._logAxisMin, 1e6);
    // The band bases are drawn from the floor.
    const bases = option.series.filter((s) => s.stack && !s.areaStyle);
    assert.ok(bases.length > 0);
    for (const b of bases) for (const [, v] of b.data) assert.equal(v, 1e6);
});

test('(b) one median of 0: the axis starts at the decade floor and the 0 is drawn there, clamped, with raw 0', () => {
    const { option } = bandOption([P50_ONE_ZERO]);
    assert.equal(option.yAxis.min, 1e6, 'decade floor of 3.2e6');
    const line = medianLine(option, 'p50');
    const zero = line.data[2];
    assert.deepEqual(zero.value, [at(2), 1e6, 0]);
    assert.equal(zero.itemStyle.color, COLORS.clamped);
    // Positive medians are unchanged and unmarked.
    assert.deepEqual(line.data[1], [at(1), 3.2e6]);

    // The tooltip shows the true value 0, not the floor.
    const fmt = createAxisLabelFormatter('time', 2, 1);
    const html = option.tooltip.formatter([{ seriesName: 'p50', value: zero.value, marker: '' }]);
    assert.ok(html.includes(fmt(0)), `tooltip shows ${fmt(0)}`);
    assert.ok(!html.includes(fmt(1e6)), 'tooltip does not show the floor');
    assert.ok(html.includes(COLORS.clamped), 'row in the clamped colour');
});

test('(c) all values 0: the chart shows a notice instead of an axis', () => {
    const zeros = new Array(N).fill(0);
    const { option } = bandOption([zeros, zeros], LOG, { max: zeros });
    assert.equal(option.graphic[0].style.text, 'all values are zero');
    assert.deepEqual(option.series, []);
    assert.equal(option.yAxis.show, false);

    // Native-resolution (dots) path too.
    const native = capturedOption(configureScatterChart, { data: [times(), zeros, zeros], format: LOG }).option;
    assert.equal(native.graphic[0].style.text, 'all values are zero');
    assert.deepEqual(native.series, []);
});

test('(d) a linear-axis percentile chart builds the same option as before the change', () => {
    // fixtures/linear_percentile_options.json was written by running
    // scatter.js at 754d8371 (before the log-axis change) on the same inputs
    // (support/percentile_option.mjs); see fixtures/README.md.
    const fixture = JSON.parse(readFileSync(new URL('./fixtures/linear_percentile_options.json', import.meta.url)));
    const band = serialise(capturedOption(configureScatterChart, support.linearBand()).option);
    const scatter = serialise(capturedOption(configureScatterChart, support.linearScatter()).option);
    assert.deepEqual(band, fixture.band);
    assert.deepEqual(scatter, fixture.scatter);
    assert.equal(band.yAxis.min, null);
    assert.equal(band.graphic, undefined);
});

test('native-resolution dots: a 0 is drawn at the floor, clamped, and kept out of the OOB band', () => {
    const p50 = [0, 2e6, 3e6, 0, 5e6, 4e6, 3e6, 2e6];
    const p99 = [1e7, 2e7, 9e9, 1e7, 2e7, 1e7, 3e7, 2e7]; // 9e9 is over range.max
    const { option, chart } = capturedOption(configureScatterChart, {
        data: [times(), p50, p99],
        format: { ...LOG, range: { max: 1e9 } },
        seriesIntervals: [p50.map((v) => [v * 0.5, v * 1.5]), p99.map((v) => [v * 0.5, v * 1.5])],
    });
    assert.equal(option.yAxis.min, 1e6, 'decade floor of the smallest positive (interval edge 1e6)');
    assert.equal(chart._logAxisMin, 1e6);
    assert.ok(chart._oobAxisMax > 1e9, 'OOB band active');
    const dots = option.series.find((s) => s.type === 'scatter' && s.name === 'p50');
    assert.deepEqual(dots.data[0].value, [at(0), 1e6, 0]);
    assert.equal(dots.data[0].itemStyle.color, COLORS.clamped);
    const p99dots = option.series.find((s) => s.type === 'scatter' && s.name === 'p99');
    assert.equal(p99dots.data[2].value[1], (() => { const l = Math.log10(1e9); return 10 ** (l + 0.15); })(), 'over-range value still in the OOB band');
    // The 0-edged uncertainty band is drawn from the floor: the first series
    // of each band stack is its lower edge; the second holds the height.
    const bandBases = option.series.filter((s, i, all) => s.stack && String(s.stack).startsWith('band-')
        && all.findIndex((o) => o.stack === s.stack) === i);
    assert.ok(bandBases.length > 0, 'a band is drawn');
    for (const b of bandBases) for (const [, v] of b.data) if (v != null) assert.ok(v >= 1e6, `band edge ${v}`);
});

// 5.x has no ±Infinity gap rule (metriken-charts 0.1.4 added one): it passes
// -Infinity to ECharts as a value. These tests check only what the log-axis
// change adds: a null, NaN or -Infinity is not drawn at the floor.
test('native-resolution dots: null, NaN and -Infinity on a log axis are not clamped at the floor', () => {
    const p50 = [3e6, null, -Infinity, NaN, 4e6, 0, 3e6, 2e6];
    const { option } = capturedOption(configureScatterChart, {
        data: [times(), p50],
        format: LOG,
    });
    assert.equal(option.yAxis.min, 1e6);
    const dots = option.series.find((s) => s.type === 'scatter' && s.name === 'p50');
    const pointAt = (j) => dots.data.find((d) => (Array.isArray(d) ? d : d.value)[0] === at(j));
    for (const j of [1, 2, 3]) {
        const d = pointAt(j);
        const y = d == null ? null : (Array.isArray(d) ? d : d.value)[1];
        assert.notEqual(y, 1e6, `input ${p50[j]} is not drawn at the floor`);
        assert.equal(d?.itemStyle, undefined, `input ${p50[j]} is not marked clamped`);
    }
    // The 0 is still clamped at the floor.
    assert.deepEqual(pointAt(5).value, [at(5), 1e6, 0]);
});

test('band render: a -Infinity median beside a 0 is not a clamped point at the floor', () => {
    const p50 = [5e6, -Infinity, 0, 8e6, 1e7, 2e7, 4e6, 6e6];
    const { option } = bandOption([p50]);
    assert.equal(option.yAxis.min, 1e6);
    const line = medianLine(option, 'p50');
    const y = (d) => (Array.isArray(d) ? d : d?.value)?.[1];
    assert.notEqual(y(line.data[1]), 1e6, '-Infinity is not drawn at the floor');
    assert.equal(line.data[1]?.itemStyle, undefined, '-Infinity is not marked clamped');
    // The 0 is still clamped at the floor.
    assert.deepEqual(line.data[2].value, [at(2), 1e6, 0]);
});

test('native-resolution dots: a -Infinity interval edge beside a 0 is not lifted to the floor', () => {
    const p50 = [3e6, 3e6, 4e6, 5e6, 4e6, 0, 3e6, 2e6];
    const intervals = p50.map((v) => [v * 0.5, v * 1.5]);
    intervals[1] = [-Infinity, 5e6];
    const { option } = capturedOption(configureScatterChart, {
        data: [times(), p50],
        format: LOG,
        seriesIntervals: [intervals],
    });
    assert.equal(option.yAxis.min, 1e6);
    const bandBases = option.series.filter((s, i, all) => s.stack && String(s.stack).startsWith('band-')
        && all.findIndex((o) => o.stack === s.stack) === i);
    assert.ok(bandBases.length > 0, 'a band is drawn');
    for (const b of bandBases) {
        const point = b.data.find(([t]) => t === at(1));
        assert.notEqual(point?.[1], 1e6, `band edge at the -Infinity interval: ${point}`);
    }
});

test('native-resolution dots: values all past range.max (+Infinity included) are drawn in the OOB band, not replaced by a notice', () => {
    const inf = times().map(() => Infinity);
    const zeros = times().map(() => 0);
    const over = times().map(() => 5e12);
    for (const data of [[times(), inf], [times(), zeros, inf], [times(), over]]) {
        const { option } = capturedOption(configureScatterChart, {
            data,
            format: { ...LOG, range: { max: 1e9 } },
        });
        assert.equal(option.graphic, undefined, 'no notice');
        assert.equal(option.yAxis.min, 1e9, 'the floor is the OOB band\'s decade, below the axis max');
        assert.ok(option.series.some((s) => s.type === 'scatter' && s.data.length > 0), 'dots drawn');
    }
});

test('band render: a 0 in the uncertainty band\'s lower edge is drawn from the floor', () => {
    const boxplot = bandColumns([P50_ONE_ZERO]);
    const uncLo = P50_ONE_ZERO.map((v) => v * 0.5);
    uncLo[4] = 0;
    boxplot[0].uncLo = Float64Array.from(uncLo);
    boxplot[0].uncHi = Float64Array.from(P50_ONE_ZERO.map((v) => v * 1.5 || 1e6));
    const { option } = capturedOption(configureScatterChart, { data: [times(), P50_ONE_ZERO], format: LOG, boxplot });
    assert.equal(option.yAxis.min, 1e6);
    const unc = option.series.filter((s) => String(s.stack ?? '').includes('unc'));
    assert.ok(unc.length > 0, 'an uncertainty band is drawn');
    const edges = unc[0].data.map((d) => (Array.isArray(d) ? d : d?.value)?.[1]).filter((v) => v != null);
    assert.ok(edges.length > 0);
    for (const v of edges) assert.ok(v >= 1e6, `uncertainty edge ${v} at or above the floor`);
});

// Latency charts set range { min: 0, max: 1e11 } (histogram_latency). With a
// value over range.max the band render parks a value above range.max in the
// OOB band and a finite value below range.min at range.min.
const LATENCY = { ...LOG, range: { min: 0, max: 1e11 } };

test('band render with the OOB band active: a -Infinity median is not drawn, and a negative median keeps its raw value', () => {
    const p50 = [5e6, -Infinity, -5, 8e6, 1e7, 2e7, 4e6, 6e6];
    const max = p50.map((v, i) => (i === 3 ? 5e11 : 2e7));
    const { option, chart } = bandOption([p50], LATENCY, { max });
    assert.ok(chart._oobAxisMax > 1e11, 'OOB band active');
    assert.equal(option.yAxis.min, 1e6);
    const line = medianLine(option, 'p50');
    const y = (d) => (Array.isArray(d) ? d : d?.value)?.[1];
    assert.ok(!(y(line.data[1]) > 0), `-Infinity is not drawn (y ${y(line.data[1])})`);
    assert.equal(line.data[1]?.itemStyle, undefined, '-Infinity is not marked clamped');
    assert.deepEqual(line.data[2].value, [at(2), 1e6, -5], 'raw value of the negative median');
});

test('dots with the OOB band active: a -Infinity is drawn as 5.33.1 drew it, in the OOB band', () => {
    const p50 = [5e6, -Infinity, 0, 8e6, 1e7, 2e7, 4e6, 5e11];
    const { option, chart } = capturedOption(configureScatterChart, { data: [times(), p50], format: LATENCY });
    const dots = option.series.find((s) => s.type === 'scatter' && s.name === 'p50');
    const pointAt = (j) => dots.data.find((d) => (Array.isArray(d) ? d : d.value)[0] === at(j));
    const oobCenter = 10 ** (Math.log10(1e11) + 0.15);
    assert.ok(chart._oobAxisMax > 1e11, 'OOB band active');
    assert.equal(pointAt(1).value[1], oobCenter);
    assert.deepEqual(pointAt(2).value, [at(2), 1e6, 0], 'the 0 is still at the floor');
});

// ── through the vendored ECharts ────────────────────────────────────────────

const rendered = [];
afterEach(() => {
    while (rendered.length) rendered.pop().dispose();
});

function rendered_chart(data, format, spec = {}) {
    const echart = echarts.init(null, null, { renderer: 'svg', ssr: true, width: 600, height: 300 });
    rendered.push(echart);
    const chart = new Chart({ attrs: {
        spec: { opts: { id: 'c', title: 't', type: 'histogram', style: 'scatter', format }, data, ...spec },
        chartsState: new ChartsState(),
        interval: 1,
    } });
    chart.echart = echart;
    chart.domNode = fakeElement();
    configureScatterChart(chart);
    return chart;
}
const yExtent = (chart) => chart.echart.getModel().getComponent('yAxis').axis.scale.getExtent();

test('ECharts draws the banded log chart from 1e6, and a default-zoom rescale keeps it', () => {
    const boxplot = bandColumns([P50_ONE_ZERO, P99]);
    const chart = rendered_chart([times(), P50_ONE_ZERO, P99], LOG,
        { series_names: ['0.5', '0.99'], boxplot, boxplotDecimated: true });
    assert.equal(yExtent(chart)[0], 1e6);
    assert.ok(yExtent(chart)[1] >= 1e10, `extent ${yExtent(chart)}`);
    chart._rescaleYAxis();
    assert.equal(yExtent(chart)[0], 1e6, 'after a default-zoom rescale');
});

test('zooming a log dots chart counts a 0 at the floor, not as an axis min of 0', () => {
    const p50 = [3e6, 4e6, 0, 0, 5e6, 6e6, 4e6, 3e6];
    const chart = rendered_chart([times(), p50, p50.map((v) => v * 10 || 2e7)], LOG, { series_names: ['0.5', '0.99'] });
    assert.equal(yExtent(chart)[0], 1e6);
    const zoom = { start: 25, end: 75 };
    chart.chartsState.zoomLevel = zoom;
    chart._applyZoom(zoom);
    const [min, max] = yExtent(chart);
    assert.ok(min > 0 && min <= 1e6, `zoomed extent ${min},${max} keeps the floor in view`);
    // The rescale writes a positive min below the floor. (ECharts ignores a
    // min of 0 on a log axis and falls back to the data extent, so the extent
    // alone would not show a 0 counted as 0.)
    const set = chart.echart.getOption().yAxis[0].min;
    assert.ok(set > 0 && set <= 1e6, `zoomed axis min ${set}`);
});

test('zooming a log dots chart leaves a null out of the axis fit', () => {
    const p50 = [3e6, 4e6, 5e6, null, 5e6, 6e6, 4e6, 3e6];
    const p99 = [3e7, 4e7, 5e7, 4e7, 5e7, 6e7, 4e7, 3e7];
    const chart = rendered_chart([times(), p50, p99], LOG, { series_names: ['0.5', '0.99'] });
    const zoom = { start: 25, end: 75 };
    chart.chartsState.zoomLevel = zoom;
    chart._applyZoom(zoom);
    const set = chart.echart.getOption().yAxis[0].min;
    assert.ok(set > 1e6, `zoomed axis min ${set} is fitted to the positive values, not the floor`);
});

test('a chart switched from log scatter to line does not keep the log floor', () => {
    const chart = rendered_chart([times(), P50_ONE_ZERO], LOG, { series_names: ['0.5'] });
    assert.equal(chart._logAxisMin, 1e6);
    chart.spec = { opts: { id: 'c', title: 't', type: 'gauge', style: 'line', format: LOG }, data: [times(), [5, 6, 7, 8, 9, 10, 11, 12]] };
    chart.configureChartByType();
    assert.equal(chart._logAxisMin, null);
});
