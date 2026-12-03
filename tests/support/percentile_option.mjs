// Builds the ECharts option a percentile chart's configure passes to
// setOption, with a stub echart that records it. Shared by
// log_axis_zero.test.mjs and the script that wrote
// fixtures/linear_percentile_options.json from the code before the log-axis
// change, so both build from the same inputs.

globalThis.document = globalThis.document || {
    documentElement: { getAttribute: () => null },
    addEventListener() {},
    removeEventListener() {},
};
globalThis.getComputedStyle = globalThis.getComputedStyle || (() => ({ getPropertyValue: () => '' }));

// 5.x's scatter.js builds the spectrum checkboxes on every render
// (ensureSpectrumCheckboxes), so the stub document has to create elements.
globalThis.document.createElement = globalThis.document.createElement || (() => stubElement());

function stubElement() {
    return {
        classList: { add() {}, remove() {}, toggle() {}, contains: () => false },
        style: {},
        querySelector: () => null,
        appendChild: (c) => c,
        addEventListener() {},
        removeEventListener() {},
    };
}

// Run `configure` on a stub chart and return the last option it set.
export function capturedOption(configure, { data, format, boxplot = null, seriesIntervals = null }) {
    const options = [];
    const chart = {
        spec: {
            opts: { id: 'c', title: 't', type: 'histogram', style: 'scatter', format },
            data,
            series_names: data.slice(1).map((_, i) => ['0.5', '0.99', '0.9999'][i]),
            ...(boxplot ? { boxplot, boxplotDecimated: true } : {}),
            ...(seriesIntervals ? { series_intervals: seriesIntervals } : {}),
        },
        interval: 1,
        domNode: stubElement(),
        chartsState: null,
        echart: {
            setOption: (o) => options.push(o),
            dispatchAction() {},
            getOption: () => null,
            on() {},
            off() {},
        },
        _rescaleYAxis() {},
    };
    configure(chart);
    // The first setOption is the full option; later ones are pin updates.
    return { option: options[0], chart };
}

// JSON form of an option for comparison: typed arrays as arrays, functions
// as a marker (their identity differs between module loads).
export function serialise(option) {
    return JSON.parse(JSON.stringify(option, (_k, v) => {
        if (typeof v === 'function') return '[function]';
        if (ArrayBuffer.isView(v)) return Array.from(v);
        return v;
    }));
}

export const T0 = 1_700_000_000;
export const N = 8;
export const times = () => Array.from({ length: N }, (_, i) => T0 + i);
const col = (a) => Float64Array.from(a);

// A decimated percentile column set with band bases of 0 and the given medians.
export function bandColumns(medians, { min = null, max = null } = {}) {
    return medians.map((m) => ({
        metric: {},
        t: times(),
        min: col(min ?? m.map(() => 0)),
        lo: col(m),
        median: col(m),
        hi: col(m),
        max: col(max ?? m.map((v) => v * 2)),
    }));
}

// The inputs of the linear-axis chart pinned by the fixture: zeros in the
// band bases and one zero in a median.
export const LINEAR_P50 = [0, 0, 5, 0, 7, 0, 0, 3];
export const LINEAR_P99 = [10, 12, 0, 14, 15, 11, 13, 12];
export const LINEAR_FORMAT = { unit_system: 'time' };
export function linearBand() {
    return {
        data: [times(), LINEAR_P50, LINEAR_P99],
        format: LINEAR_FORMAT,
        boxplot: bandColumns([LINEAR_P50, LINEAR_P99]),
    };
}
export function linearScatter() {
    return {
        data: [times(), LINEAR_P50, LINEAR_P99],
        format: LINEAR_FORMAT,
        seriesIntervals: [LINEAR_P50.map((v) => [v * 0.9, v * 1.1]), LINEAR_P99.map((v) => [v * 0.9, v * 1.1])],
    };
}
