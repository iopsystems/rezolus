// A value of 0 or less has no position on a log axis. On a `type: 'log'` axis
// with no explicit `min`, ECharts 5.4 sets the extent to [1, 10] when any
// series holds one, so every positive value leaves the plot
// (iopsystems/metriken#431). The ECharts 6.1.0 vendored here leaves such values
// out of the extent, but still returns [1, 10] when every value is 0 or less.
// Percentile charts get 0 from real data: a latency measured in jiffies is 0
// when the phase crosses no tick.
//
// The fix used by the percentile charts: set the axis `min` to the decade
// floor of the smallest positive value drawn, and draw each value of 0 or less
// at that floor, marked as clamped with its true value kept for the tooltip.

// 10^floor(log10(v)) for a positive finite `v`, corrected for log10 rounding
// so that 1e6 maps to 1e6 and 999999 to 1e5.
export function decadeFloor(v) {
    let p = Math.pow(10, Math.floor(Math.log10(v)));
    if (p > v) p /= 10;
    else if (p * 10 <= v) p *= 10;
    return p;
}

// Summary of the values in `columns` (arrays or typed arrays; null entries are
// skipped): the smallest positive finite value, and whether any finite value
// was 0 or less.
export function scanLogValues(columns) {
    let minPositive = Infinity;
    let nonPositive = false;
    let negative = false;
    for (const col of columns) {
        if (!col) continue;
        for (let i = 0; i < col.length; i++) {
            const v = col[i];
            if (typeof v !== 'number' || !Number.isFinite(v)) continue;
            if (v > 0) {
                if (v < minPositive) minPositive = v;
            } else {
                nonPositive = true;
                if (v < 0) negative = true;
            }
        }
    }
    return {
        floor: minPositive === Infinity ? null : decadeFloor(minPositive),
        nonPositive,
        negative,
    };
}

// The notice a log-axis chart shows in place of an axis when it has no
// positive value to draw.
export function logAxisNoticeText({ nonPositive, negative }) {
    if (negative) return 'no positive values to draw on a log axis';
    if (nonPositive) return 'all values are zero';
    return 'no data';
}

// An ECharts `graphic` element centred on the chart carrying `text`.
export function logAxisNoticeGraphic(text, color, fontSize = 13) {
    return [{
        id: 'log-axis-notice',
        type: 'text',
        left: 'center',
        top: 'middle',
        silent: true,
        style: { text, fill: color, fontSize },
    }];
}
