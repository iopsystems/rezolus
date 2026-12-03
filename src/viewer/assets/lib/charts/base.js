import {
    createAxisLabelFormatter,
} from './util/units.js';
import { formatDateTime } from './util/utils.js';
import { COLORS, CHART_PALETTE } from './util/colormap.js';
import { FONTS } from './util/fonts.js';

export function isDarkTheme() {
    return typeof document !== 'undefined'
        && document.documentElement?.getAttribute('data-theme') !== 'light';
}

export const TIME_AXIS_FORMATTER = {
    year: '{yyyy}',
    month: '{MMM}',
    day: '{d}',
    hour: '{HH}:{mm}',
    minute: '{HH}:{mm}',
    second: '{HH}:{mm}:{ss}',
    millisecond: '{hh}:{mm}:{ss}.{SSS}',
    none: '{hh}:{mm}:{ss}.{SSS}',
};

/**
 * Apply a no-data placeholder to a chart.
 *
 * By default, collapses the chart to a compact 56px bar with a muted title.
 * When `chart.spec.noCollapse` is set (e.g. cgroups section where data
 * arrives after user selection), shows only the title at full height instead.
 */
export function applyNoData(chart) {
    if (chart.spec.noCollapse) {
        chart.echart.setOption({ backgroundColor: 'transparent' }, { notMerge: true });
        return;
    }
    chart.echart.clear();
    chart.domNode.classList.add('no-data');
}

// Events (hairlines + description bubbles) only render in the curated
// Notebook / Report views, never in the raw metric sections.
export function isEventDisplayAllowed() {
    if (typeof m === 'undefined' || !m.route?.get) return false;
    const route = m.route.get() || '';
    return route.startsWith('/notebook') || route.startsWith('/report');
}

// Event editing (the "+ Add Event" affordance) is narrower still —
// Notebook only — so casual viewers can't mutate what they inspect.
export function isEventEditingAllowed() {
    if (typeof m === 'undefined' || !m.route?.get) return false;
    const route = m.route.get() || '';
    return route.startsWith('/notebook');
}

// Inner HTML for the freeze footer. Two states:
//   - frozen → FROZEN (+ + Add Event in Notebook)
//   - not frozen → click-to-freeze hint
// Exported so chart.js can reuse the same HTML on freeze toggle without
// duplicating the branch logic.
export function buildFreezeFooterContent(chart) {
    const frozen = chart && chart._tooltipFrozen;
    if (frozen) {
        const addLink = isEventEditingAllowed()
            ? `<a href="#" class="tooltip-add-event" data-chart-id="${chart.chartId}" style="display: block; margin-top: 4px; padding-top: 4px; border-top: 1px solid ${COLORS.borderMuted}; color: ${COLORS.accent}; text-decoration: none;">+ Add Event</a>`
            : '';
        return `<span class="tooltip-freeze-state">FROZEN · click to unfreeze</span>${addLink}`;
    }
    return `<span class="tooltip-freeze-state">click to freeze</span>`;
}

/**
 * Tooltip freeze footer HTML. Shows current freeze state + (in Notebook)
 * the "+ Add Event" affordance.
 */
export function getTooltipFreezeFooter(chart) {
    const frozen = chart && chart._tooltipFrozen;
    const color = frozen ? COLORS.accent : COLORS.fgMuted;
    return `<div class="tooltip-freeze-footer" style="border-top: 1px solid ${COLORS.borderMuted}; margin-top: 6px; padding-top: 4px; margin-bottom: -6px; font-size: ${FONTS.footnote.fontSize}px; color: ${color}; text-align: center;">
        ${buildFreezeFooterContent(chart)}
    </div>`;
}

/**
 * Approximates echarts' built-in tooltip formatter, but with our own x axis formatting
 * (using formatDateTime) and our own value formatting (using valueFormatter).
 */
export function getTooltipFormatter(valueFormatter, pinnedSet, chart, style) {
    return (paramsArray) => {
        const hasPins = pinnedSet && pinnedSet.size > 0;

        const sortedParams = [...paramsArray].sort((a, b) => {
            const aName = a.seriesName;
            const bName = b.seriesName;

            if (hasPins) {
                const aPinned = pinnedSet.has(aName);
                const bPinned = pinnedSet.has(bName);
                if (aPinned && !bPinned) return -1;
                if (!aPinned && bPinned) return 1;
            }

            // Largest value first, using the raw value (value[2]) when a row
            // has one; rows with no value go last.
            const aVal = a.value[2] != null ? a.value[2] : a.value[1];
            const bVal = b.value[2] != null ? b.value[2] : b.value[1];
            const aNone = aVal == null || Number.isNaN(aVal);
            const bNone = bVal == null || Number.isNaN(bVal);
            if (aNone !== bNone) return aNone ? 1 : -1;
            if (!aNone && aVal !== bVal) return aVal > bVal ? -1 : 1;

            // Ties keep name order.
            const aHasId = aName.startsWith('id=');
            const bHasId = bName.startsWith('id=');

            if (aHasId && bHasId) {
                return aName.localeCompare(bName, undefined, { numeric: true });
            } else if (aHasId) {
                return -1;
            } else if (bHasId) {
                return 1;
            } else {
                // Descending so higher percentiles (p99.99) appear above lower (p50)
                return bName.localeCompare(aName, undefined, { numeric: true });
            }
        });

        const result =
            `<div style="${FONTS.cssSans}">
                <div style="${FONTS.cssMono} font-size: ${FONTS.tooltipTimestamp.fontSize}px; color: ${COLORS.fgSecondary}; margin-bottom: 8px;">
                    ${formatDateTime(paramsArray[0].value[0])}
                </div>
                <div style="display: flex; flex-direction: column; gap: 4px;">
                    ${sortedParams.map(p => {
                        const faded = hasPins && !pinnedSet.has(p.seriesName);
                        const isClamped = p.value[2] != null;
                        const nameColor = faded ? COLORS.fgMuted : COLORS.fgSecondary;
                        const opacity = faded ? 'opacity: 0.5;' : '';
                        let marker, valColor, displayValue;
                        if (style === 'scatter') {
                            // Scatter/percentile: red dot marker, red text, show raw value
                            valColor = faded ? COLORS.fgMuted : (isClamped ? COLORS.clamped : COLORS.fg);
                            marker = isClamped && !faded
                                ? `<span style="display:inline-block;margin-right:4px;border-radius:10px;width:10px;height:10px;background-color:${COLORS.clamped};"></span>`
                                : p.marker;
                            displayValue = valueFormatter(isClamped ? p.value[2] : p.value[1]);
                        } else {
                            // Line/multi: normal color, (raw: value) annotation
                            valColor = faded ? COLORS.fgMuted : COLORS.fg;
                            marker = p.marker;
                            displayValue = valueFormatter(p.value[1]);
                            if (isClamped) {
                                displayValue += ` <span style="color: ${COLORS.fgMuted};">(raw: ${valueFormatter(p.value[2])})</span>`;
                            }
                        }
                        return `<div style="display: flex; justify-content: space-between; align-items: center; gap: 16px; ${opacity}">
                        <span style="display: flex; align-items: center; gap: 6px;">
                            ${marker}
                            <span style="color: ${nameColor}; font-size: ${FONTS.tooltipLabel.fontSize}px;">${p.seriesName}</span>
                        </span>
                        <span style="${FONTS.cssMono} font-weight: ${FONTS.tooltipValue.fontWeight}; font-size: ${FONTS.tooltipValue.fontSize}px; color: ${valColor};">
                            ${displayValue}
                        </span>
                    </div>`;
                    }).join('')}
                </div>
                ${getTooltipFreezeFooter(chart)}
            </div>`;

        return result;
    }
}

// Plot-area top offset (pixels from the top of the Chart component
// div to the top of the echarts grid). Chart modules that add a
// legend above the plot (scatter, line-overlay, heatmap,
// histogram_heatmap) push the grid down by this amount.
//
// Keep in sync with the .compare-slot-label / .compare-split-label
// `top: 44px` rules in style.css — those labels sit in the header
// band that precedes the grid.
export const CHART_GRID_TOP_WITH_LEGEND = 71;

// Fixed left gutter (in px) for histogram-family charts: percentile
// scatter, full-spectrum quantile heatmap, and tail-spectrum quantile
// heatmap. All three share the same gutter so toggling between them
// keeps the y-axis position rock-steady. Sized to fit typical formatted
// histogram labels (e.g. "100 μs", "1.5 ms", "p99.99") in the
// JetBrains Mono 10px axis font; containLabel is set to false on
// these charts so the value here is the actual rendered gutter.
export const HISTOGRAM_CHART_GRID_LEFT = 60;

export function getBaseOption() {
    return {
        grid: {
            left: '12',
            right: '17',
            top: '62',
            bottom: '24',
            containLabel: true,
        },
        xAxis: {
            type: 'time',
            min: 'dataMin',
            max: 'dataMax',
            splitNumber: 5,
            axisLine: { show: false },
            axisTick: { show: false },
            axisLabel: {
                color: COLORS.fgSecondary,
                ...FONTS.axisLabel,
                formatter: TIME_AXIS_FORMATTER,
                // No label at the right edge: it would sit against the plot's
                // edge whenever the window ends on a tick.
                showMaxLabel: false,
                // Drop colliding labels rather than overprinting them. During a
                // zoom's intermediate merge echarts can briefly lay out every
                // tick before it recomputes spacing; without this they overlap
                // into an unreadable smear.
                hideOverlap: true,
            },
            splitLine: {
                show: true,
                lineStyle: {
                    color: COLORS.gridLine,
                    type: 'dashed',
                }
            },
        },
        tooltip: {
            trigger: 'axis',
            confine: true,
            axisPointer: {
                type: 'line',
                snap: true,
                animation: false,
                lineStyle: {
                    color: COLORS.accent,
                    opacity: 0.6,
                    width: 1,
                },
                label: {
                    backgroundColor: COLORS.bgCard,
                    borderColor: COLORS.borderSubtle,
                    color: COLORS.fg,
                    ...FONTS.axisLabel,
                }
            },
            textStyle: {
                color: COLORS.fg,
                ...FONTS.tooltipBody,
            },
            backgroundColor: COLORS.bgCard,
            borderColor: COLORS.borderDefault,
            borderWidth: 1,
            padding: [12, 14],
            extraCssText: `background-color: ${COLORS.bgCard} !important; box-shadow: 0 8px 24px ${COLORS.shadow}; border-radius: 8px;`,
        },
        // Invisible toolbox workaround for drag-to-zoom as default behavior.
        // https://github.com/apache/echarts/issues/13397#issuecomment-814864873
        toolbox: {
            orient: 'vertical',
            itemSize: 13,
            top: 15,
            right: -6,
            feature: {
                dataZoom: {
                    yAxisIndex: 'none',
                    // A faint tint, so the series and the axis pointer show
                    // through the selection while dragging.
                    brushStyle: { color: 'rgba(210, 219, 238, 0.2)' },
                    icon: {
                        zoom: 'path://',
                        back: 'path://',
                    },
                },
            },
        },
        textStyle: {
            color: COLORS.fg,
            fontFamily: FONTS.sans,
        },
        darkMode: isDarkTheme(),
        backgroundColor: 'transparent',
        color: CHART_PALETTE,
    };
}

export function getBaseYAxisOption(logScale, unitSystem) {
    return {
        type: logScale ? 'log' : 'value',
        logBase: 10,
        scale: true,
        min: null,
        max: null,
        axisLine: { show: false },
        axisTick: { show: false },
        axisLabel: {
            color: COLORS.fgSecondary,
            ...FONTS.axisLabel,
            margin: 12,
            formatter: unitSystem ?
                createAxisLabelFormatter(unitSystem) :
                function (value) {
                    if (logScale && Math.abs(value) >= 1000) {
                        return value.toExponential(0);
                    }
                    if (Math.abs(value) > 10000 || (Math.abs(value) > 0 && Math.abs(value) < 0.01)) {
                        return value.toExponential(1);
                    }
                    return value;
                }
        },
        splitLine: {
            lineStyle: {
                color: COLORS.gridLine,
                type: 'dashed',
            }
        }
    };
}

/**
 * Merge a custom x-axis label formatter over baseOption.xAxis,
 * preserving the surrounding axisLabel config. Returns null when the
 * formatter is falsy, matching the `? xAxisOverride : null` pattern
 * used at call sites so `{ xAxis: override }` only materializes when
 * there's an override to apply.
 */
export function overrideXAxisFormatter(baseXAxis, customFormatter) {
    if (!customFormatter) return null;
    return {
        ...baseXAxis,
        axisLabel: {
            ...(baseXAxis.axisLabel || {}),
            formatter: customFormatter,
        },
    };
}

/**
 * Build the right-aligned circle-swatch legend shared by scatter and
 * multi-series line overlays. Pass `{ tooltipFormatter }` when the
 * legend should show hover tooltips (scatter); omit it for bare line
 * overlays. The caller is responsible for pairing this with
 * `grid: { ..., top: '71' }` on the plot's option.
 */
export function buildOverlayLegendOption(names, { tooltipFormatter, top = '42', right = '16' } = {}) {
    const legendItemW = 56;
    const textStyleBase = {
        color: COLORS.fgSecondary,
        ...FONTS.legend,
        width: legendItemW,
        borderColor: 'transparent',
        borderWidth: 1,
        borderRadius: 3,
        padding: [2, 4],
    };
    const legend = {
        show: true,
        right,
        top,
        icon: 'circle',
        itemWidth: 8,
        itemHeight: 8,
        itemGap: 0,
        formatter: (name) => name.padEnd(6),
        textStyle: textStyleBase,
        data: names.map((name) => ({
            name,
            itemStyle: { borderColor: 'transparent', borderWidth: 2 },
            textStyle: {
                color: COLORS.fgSecondary,
                backgroundColor: 'transparent',
                borderColor: 'transparent',
                borderWidth: 1,
                borderRadius: 3,
                padding: [2, 4],
                width: legendItemW,
            },
        })),
    };
    if (tooltipFormatter) {
        legend.tooltip = { show: true, formatter: tooltipFormatter };
    }
    return legend;
}

/**
 * Calculate the minimum zoom span (as a percentage of total duration)
 * to prevent zooming tighter than 5x the sample interval.
 */
export function calculateMinZoomSpan(timeData) {
    if (!timeData || timeData.length < 2) return 0.1;
    const sampleInterval = timeData[1] - timeData[0];
    const totalDuration = timeData[timeData.length - 1] - timeData[0];
    return Math.max(0.1, (sampleInterval * 5 / totalDuration) * 100);
}

/**
 * Standard dataZoom config for charts with a time x-axis.
 */
export function getDataZoomConfig(minZoomSpan) {
    return [{
        type: 'slider',
        show: false,
        xAxisIndex: 0,
        minSpan: minZoomSpan,
        filterMode: 'none',
    }];
}

// True when `option.series` has the same shape (count + per-index series type)
// as what's currently rendered on the echart. Used to decide whether a zoom
// drill-down refetch can be applied as an in-place merge (structure unchanged →
// echarts diffs the data, no flash) or must rebuild (structure changed, e.g. a
// percentile chart flipping between decimated bands (line) and native dots
// (scatter) — a merge there would leave stale series overlaid).
function sameSeriesShape(chart, option) {
    if (!chart.echart) return false;
    const cur = chart.echart.getOption()?.series;
    const next = option?.series;
    if (!Array.isArray(cur) || !Array.isArray(next) || cur.length !== next.length) return false;
    for (let i = 0; i < next.length; i++) {
        if ((cur[i]?.type || '') !== (next[i]?.type || '')) return false;
    }
    return true;
}

/**
 * Apply a chart option with notMerge and re-enable drag-to-zoom.
 *
 * setOption({notMerge:true}) wipes the dataZoom component and the
 * fresh component synchronously fires a 'datazoom' event with the
 * default {start:0, end:100} range. That event is indistinguishable
 * from a user dragging their selection to cover the full axis
 * (both are batch-carrying events with the same payload), so we
 * tag the chart with `_suppressZoomEvents` around the setOption
 * call. The datazoom handler on chart.js checks this flag and
 * short-circuits — keeping the reconfigure's side-effect event
 * out of chartsState.setZoom() without needing a payload-shape
 * heuristic that might misclassify a genuine user reset.
 */
export function applyChartOption(chart, option) {
    chart.domNode.classList.remove('no-data');
    // Zoom drill-down refine: while a drill-down refetch is in flight
    // (chartsState._zoomRefine), swap in the refetched window's data via a MERGE
    // update so the echart isn't torn down and rebuilt — the chart sharpens in
    // place with no flash. Gated entirely on the option so it generalizes across
    // styles (line boxplots, percentile bands, bucket/quantile heatmaps):
    //   • the option must carry a dataZoom (so we can reset the window; excludes
    //     `multi`, which has none — a merge there would keep the drag selection);
    //   • the series shape must match what's rendered (excludes a scatter that
    //     flipped band↔dots, which would leave stale series overlaid).
    // A merge keeps the prior dataZoom (the drag selection), so force it to the
    // new window's full extent; the refetched data spans exactly that window.
    const merge = !!(chart.chartsState && chart.chartsState._zoomRefine)
        && Array.isArray(option.dataZoom)
        && sameSeriesShape(chart, option);
    if (merge) {
        option = { ...option, dataZoom: option.dataZoom.map((dz) => ({ ...dz, start: 0, end: 100 })) };
    }
    chart._suppressZoomEvents = true;
    try {
        chart.echart.setOption(option, { notMerge: !merge });
    } finally {
        chart._suppressZoomEvents = false;
    }
    chart.echart.dispatchAction({
        type: 'takeGlobalCursor',
        key: 'dataZoomSelect',
        dataZoomSelectActive: true,
    });
}

// Re-export for convenience — chart modules import these from base.js
export { COLORS, CHART_PALETTE, FONTS };
