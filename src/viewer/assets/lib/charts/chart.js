
import {
    configureLineChart
} from './line.js';
import {
    configureScatterChart
} from './scatter.js';
import {
    configureHeatmap
} from './heatmap.js';
import {
    configureHistogramHeatmap
} from './histogram_heatmap.js';
import {
    configureQuantileHeatmap
} from './quantile_heatmap.js';
import {
    configureMultiSeriesChart
} from './multi.js';
import globalColorMapper, { COLORS } from './util/colormap.js';
import { themeVersion } from '../ui/theme.js';
import { resolveStyle, resolvedStyle } from './metric_types.js';
import { eventsStore } from '../events/events_store.js';
import { buildMarkLine, buildRangeSpans, formatDuration, isRangeEvent } from './event_markers.js';
import { openEventForm, openEventInfo } from '../events/event_form.js';
import { buildFreezeFooterContent, isEventEditingAllowed, isEventDisplayAllowed } from './base.js';


export class ChartsState {
    // Zoom state for synchronization across charts.
    // Shape: { start?: 0-100, end?: 0-100, startValue?: ms, endValue?: ms }
    // Treated as a whole — consumers should read via the observable
    // subscribeZoom() callback when they need to react to changes.
    // Direct reads (TimeRangeBar's `.globalZoom`, `isDefaultZoom`, etc.)
    // stay fine, but `zoomLevel` MUST ONLY be mutated via setZoom().
    zoomLevel = null;
    // 'global' (time bar) | 'local' (chart drag/scroll) | null
    zoomSource = null;
    // Global zoom — always percentage-based { start, end } (0-100).
    // Tracks what the time bar shows. Only updated when source === 'global'.
    globalZoom = null;
    // All `Chart` instances, mapped by id
    charts = new Map();
    // Zoom subscribers. Each entry receives (zoom, source) synchronously
    // after setZoom produces a diff.
    _zoomSubs = new Set();
    // Compare-mode cursor subscribers, keyed by compare-group id (the
    // parent spec's opts.id). Two subscribers per group max — the
    // baseline and experiment halves of a side-by-side pair.
    _compareCursorSubs = new Map();  // groupId → Set<fn>
    // Global color mapper - for consistent cgroup colors
    colorMapper = globalColorMapper;
    // True only while a display-mode zoom drill-down is refetching the
    // narrower window. It flips the reconfigure of structurally-stable charts
    // (line/multi boxplots) from a notMerge rebuild — which tears the echart
    // down and flashes between the coarse preview and the crisp data — to a
    // merge update, so the line sharpens in place. See app.js applyDisplayWindow
    // and base.js applyChartOption.
    _zoomRefine = false;

    // Resets charts state. It's assumed that each individual chart
    // will be disposed of when it is removed from the DOM.
    clear() {
        this.zoomLevel = null;
        this.zoomSource = null;
        this.globalZoom = null;
        this.charts.clear();
        this._zoomSubs.clear();
        this._compareCursorSubs.clear();
    }

    isDefaultZoom() {
        return !this.zoomLevel || (this.zoomLevel.start === 0 && this.zoomLevel.end === 100);
    }

    /** Returns true when any chart has a local zoom, frozen tooltip, or pinned series. */
    hasActiveSelection() {
        const hasLocalZoom = this.zoomSource === 'local' && !this.isDefaultZoom();
        if (hasLocalZoom) return true;
        return Array.from(this.charts.values()).some(c =>
            c._tooltipFrozen || (c.pinnedSet && c.pinnedSet.size > 0)
        );
    }

    /**
     * Subscribe to zoom changes. The callback fires synchronously from
     * inside setZoom() with (zoom, source) whenever setZoom produces an
     * actual change. Idempotent writes (same zoom as current) do not
     * fire subscribers — that's how echo events from echarts' own
     * programmatic dispatches are suppressed by construction.
     * Returns an unsubscribe function.
     */
    subscribeZoom(fn) {
        this._zoomSubs.add(fn);
        return () => { this._zoomSubs.delete(fn); };
    }

    /**
     * Subscribe to compare-mode cursor events for a group. The
     * callback fires synchronously from inside publishCompareCursor
     * when a sibling chart in the same compare group hovers / leaves
     * a cell. Payload is either { timeMs, qIdx, sourceChartId } or
     * null (cursor left the publishing chart).
     *
     * Self-sourced events (when sourceChartId equals the subscriber's
     * own id) are filtered by the publisher; subscribers don't need to
     * filter themselves.
     *
     * Returns an unsubscribe function.
     */
    subscribeCompareCursor(groupId, fn) {
        if (!groupId) return () => {};
        let set = this._compareCursorSubs.get(groupId);
        if (!set) {
            set = new Set();
            this._compareCursorSubs.set(groupId, set);
        }
        set.add(fn);
        return () => {
            const s = this._compareCursorSubs.get(groupId);
            if (!s) return;
            s.delete(fn);
            if (s.size === 0) this._compareCursorSubs.delete(groupId);
        };
    }

    /**
     * Publish a compare-mode cursor event to all subscribers in the
     * group EXCEPT the source chart itself. Payload shape:
     *   { timeMs, qIdx, sourceChartId } | null
     * `null` clears (the cursor left the source chart).
     */
    publishCompareCursor(groupId, payload) {
        if (!groupId) return;
        const set = this._compareCursorSubs.get(groupId);
        if (!set) return;
        const sourceId = payload?.sourceChartId;
        for (const fn of set) {
            // Subscribers tag their fn with `_chartId` (set in
            // quantile_heatmap.js) so we can skip the publisher's own
            // copy without round-tripping through the event payload.
            if (sourceId && fn._chartId === sourceId) continue;
            fn(payload);
        }
    }

    /**
     * The ONE writer for zoomLevel / zoomSource / globalZoom. Any path
     * that changes zoom — user drag on a chart, TimeRangeBar drag,
     * selection restore, reset — goes through here.
     *
     * Diffs against the current zoomLevel. When the proposed zoom is
     * effectively identical to the current one, returns false without
     * notifying subscribers (this is the echo guard). Otherwise writes
     * the new zoom and notifies every zoom subscriber synchronously.
     *
     * @param {{start?: number, end?: number, startValue?: number, endValue?: number} | null} zoom
     * @param {{ source?: 'global' | 'local' | null }} opts
     * @returns {boolean} true when the store was updated, false on no-op.
     */
    setZoom(zoom, { source = this.zoomSource, originChart = null, silent = false } = {}) {
        const next = normalizeZoom(zoom);
        const zoomLevelChanged = !zoomEqual(this.zoomLevel, next);
        const sourceChanged = source !== this.zoomSource;
        // Bail only if NEITHER the zoom value NOR the source changed.
        // A pure source promotion (e.g. Match Selection taking a local
        // chart zoom to 'global') must go through so globalZoom is
        // written — even though the percentages match what the local
        // zoom already recorded. zoomEqual alone was bailing on that
        // case, leaving globalZoom=null and desyncing TimeRangeBar +
        // the section-switch snap branch.
        if (!zoomLevelChanged && !sourceChanged) return false;
        this.zoomLevel = next;
        this.zoomSource = source;
        if (source === 'global') {
            this.globalZoom = next == null
                ? null
                : { start: next.start ?? 0, end: next.end ?? 100 };
        }
        // Fan-out only when the zoom value actually changed. On a
        // pure source promotion, every chart is already at this zoom
        // and re-dispatching would be a wasted round-trip through
        // every echart + downsample handler.
        //
        // `silent` updates the stored zoom WITHOUT the visual fan-out. The
        // display-mode drill-down uses it: it clears the zoom state before
        // refetching the narrower window, but must NOT first snap every chart
        // back out to full range (that flashes the old full-range data for the
        // refetch's duration — a bouncy "intermediate state"). The charts keep
        // showing the drag-selection until the refetch's reconfigure replaces
        // the data and resets the dataZoom to the new window's full extent.
        if (zoomLevelChanged && !silent) {
            this.charts.forEach(chart => {
                if (chart === originChart) return;
                if (chart._applyZoom) chart._applyZoom(this.zoomLevel);
            });
        }
        for (const fn of this._zoomSubs) fn(this.zoomLevel, this.zoomSource);
        return true;
    }

    // Reset zoom level on all charts — same writer path as every other
    // zoom change, so subscribers see a single {start:0, end:100}
    // notification rather than an ad-hoc forEach dispatch.
    resetZoom() {
        this.setZoom({ start: 0, end: 100 }, { source: 'global' });
    }

    /**
     * Re-apply the current zoomLevel to every registered chart
     * without changing state. Zoom application is idempotent (diff in
     * setZoom, same on echart.dispatchAction), so this is safe to call
     * any time a set of charts may have mounted out of sync with the
     * store — most importantly on section switch, where the new
     * section's charts mount fresh and need the current zoom written
     * onto their echart instances. Cheap no-op when zoomLevel is null.
     */
    replayZoom() {
        const z = this.zoomLevel;
        this.charts.forEach(chart => {
            if (chart._applyZoom) chart._applyZoom(z);
        });
    }

    // Reset zoom and clear all pin selections and frozen tooltips
    // (preserves heatmap/percentile toggle). Pin state is per-chart;
    // scatter charts that own a pinnedSet clear it in _clearPins below.
    resetAll() {
        this.resetZoom();
        this.charts.forEach(chart => {
            if (chart._clearPins) chart._clearPins();
            if (chart._tooltipFrozen) {
                chart._toggleTooltipFreeze(false);
            }
            // Hide any visible tooltips and axis pointer lines
            chart.dispatchAction({ type: 'hideTip' });
            chart.dispatchAction({ type: 'updateAxisPointer', currTrigger: 'leave' });
        });
    }
}

// Normalize a caller-supplied zoom value into the canonical shape
// stored on ChartsState. null means "no zoom"; an object with only
// NaN/undefined fields also collapses to null so callers don't have
// to pre-sanitize.
function normalizeZoom(zoom) {
    if (zoom == null) return null;
    const out = {};
    if (Number.isFinite(zoom.start)) out.start = zoom.start;
    if (Number.isFinite(zoom.end)) out.end = zoom.end;
    if (Number.isFinite(zoom.startValue)) out.startValue = zoom.startValue;
    if (Number.isFinite(zoom.endValue)) out.endValue = zoom.endValue;
    if (Object.keys(out).length === 0) return null;
    return out;
}

// Zoom equality with a tiny epsilon, so programmatic echoes that
// round-trip through echarts' internal arithmetic don't count as a
// real change. Prefer percentage comparison when both sides have it.
const ZOOM_EPS = 1e-6;
function zoomEqual(a, b) {
    if (a === b) return true;
    if (a == null || b == null) return false;
    const near = (x, y) => Math.abs(x - y) <= ZOOM_EPS;
    if (Number.isFinite(a.start) && Number.isFinite(b.start)
        && Number.isFinite(a.end) && Number.isFinite(b.end)) {
        return near(a.start, b.start) && near(a.end, b.end);
    }
    if (Number.isFinite(a.startValue) && Number.isFinite(b.startValue)
        && Number.isFinite(a.endValue) && Number.isFinite(b.endValue)) {
        return near(a.startValue, b.startValue) && near(a.endValue, b.endValue);
    }
    return false;
}

// Cheap same-shape heuristic for detecting "structurally identical"
// data arrays. Compare-mode strategies rebuild triples/matrix arrays
// on every Mithril redraw even when the underlying capture data hasn't
// changed; comparing array reference alone would force a reconfigure
// (and wipe the zoom) on every render. Sample length + first/last
// element; if those match we treat the arrays as equivalent for the
// purposes of triggering a re-configure. False positives just mean
// "zoom preserved through a genuine data swap" which is still
// recoverable via the Reset button.
function shallowSameShape(a, b) {
    if (a === b) return true;
    if (!Array.isArray(a) || !Array.isArray(b)) return false;
    if (a.length !== b.length) return false;
    if (a.length === 0) return true;
    return sameHead(a[0], b[0]) && sameHead(a[a.length - 1], b[b.length - 1]);
}
function sameHead(a, b) {
    if (a === b) return true;
    if (Array.isArray(a) && Array.isArray(b)) {
        if (a.length !== b.length) return false;
        for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
        return true;
    }
    return false;
}

// Compare two compare-mode `multiSeries` arrays for a meaningful change.
// Each entry has its own `timeData` / `valueData`; a refetch produces
// fresh arrays. Reference equality on the entry pair is enough for the
// happy "no change" case; otherwise probe length + head/tail of each
// series's valueData AND timeData. Both matter: a refetch changes the
// values, while an anchor change (the "Align on" control, a linked
// anchor) rebases the timestamps and leaves every value as it was, and
// a comparison on values alone let the overlay sit where it was after
// the user picked an event to align on. Returns `true` when reconfigure
// is warranted.
function multiSeriesDiffers(a, b) {
    if (a === b) return false;
    if (!Array.isArray(a) || !Array.isArray(b)) return Array.isArray(a) !== Array.isArray(b);
    if (a.length !== b.length) return true;
    for (let i = 0; i < a.length; i++) {
        const ai = a[i];
        const bi = b[i];
        if (ai === bi) continue;
        if (!ai || !bi) return true;
        if (ai.valueData !== bi.valueData
            && !shallowSameShape([ai.valueData], [bi.valueData])) return true;
        if (ai.timeData !== bi.timeData
            && !shallowSameShape([ai.timeData], [bi.timeData])) return true;
    }
    return false;
}

// Compare two family bands for a change worth a reconfigure: presence,
// shape (kind, k, member count) or the bounds themselves, compared
// element-wise (a redraw rebuilds equal arrays, which must read as same).
function familyBandDiffers(a, b) {
    if (a === b) return false;
    if (!a || !b) return true;
    if (a.kind !== b.kind || a.k !== b.k || a.members !== b.members) return true;
    return !shallowSameShape([a.lower], [b.lower]) || !shallowSameShape([a.upper], [b.upper]);
}

// Chart component - uses echarts to render a chart
export class Chart {
    constructor(vnode) {
        this.domNode = null; // not available until oncreate
        this.chartId = vnode.attrs.spec.opts.id;
        this.spec = vnode.attrs.spec;
        this.chartsState = vnode.attrs.chartsState;
        this.interval = vnode.attrs.interval; // sampling interval in seconds
        this.resizeObserver = null;
        this.observer = null;
        this.echart = null;
        this._themeVersion = themeVersion;
    }

    oncreate(vnode) {
        this.domNode = vnode.dom;

        // Set up the Intersection Observer to lazy load the chart
        const observer = new IntersectionObserver((entries) => {
            const hasIntersection = entries.some(entry => entry.isIntersecting);
            if (hasIntersection) {
                this.initEchart();
                observer.unobserve(this.domNode);
            }
        }, {
            root: null, // Use viewport as root
            rootMargin: '1px', // Load when within 1px of viewport
            threshold: 0.01 // Trigger when at least 1% visible
        });

        observer.observe(this.domNode);

        // Resize charts when their container size changes (window resize, zoom, etc.)
        this.resizeObserver = new ResizeObserver(() => {
            if (this.echart) {
                this.echart.resize();
                this._renderEventBubbles();
            }
        });
        this.resizeObserver.observe(this.domNode);
        this.observer = observer;
    }

    onupdate(vnode) {
        const oldSpec = this.spec;
        this.spec = vnode.attrs.spec;
        this.interval = vnode.attrs.interval;

        // Re-render if data changed, format changed, or theme was toggled.
        // A new spec.data *reference* alone isn't enough to justify a
        // full reconfigure — compare-mode strategies rebuild the triples
        // array on every Mithril redraw, which would otherwise wipe the
        // echarts zoom/cursor state on the experiment slot after every
        // tooltip / scroll / hover. Treat equal-length arrays with
        // identical head elements as "same data" to skip the reconfigure
        // in the common case. Theme/format changes still force it.
        const themeChanged = this._themeVersion !== themeVersion;
        const formatChanged = oldSpec.opts?.format !== this.spec.opts?.format;
        const dataChanged = oldSpec.data !== this.spec.data
            && !shallowSameShape(oldSpec.data, this.spec.data);
        // Compare-mode heatmap slots and diff heatmaps carry the rebased
        // axis in `time_data` and hand in the same cell `data`, so an
        // anchor change alters `time_data` alone; without this term the
        // slot kept its old axis after the user picked an event to
        // align on.
        const timeDataChanged = oldSpec.time_data !== this.spec.time_data
            && !shallowSameShape([oldSpec.time_data], [this.spec.time_data]);
        // Compare-mode line/scatter sub-charts carry their per-capture
        // series in `spec.multiSeries`, not `spec.data`. An experiment
        // refetch (granularity change) only swaps the multiSeries
        // entries — `spec.data` (the baseline arrays) often look
        // identical across renders, so shallowSameShape would say "no
        // change" and the chart would render stale experiment dots.
        // Detect a multiSeries swap explicitly.
        const multiSeriesChanged = multiSeriesDiffers(oldSpec.multiSeries, this.spec.multiSeries);
        // Compare-mode quantile heatmap (Full ↔ Tail toggle) feeds in
        // data of identical shape (100 quantile cols, same time range)
        // for either kind, so shallowSameShape returns true and a kind
        // switch alone wouldn't trigger reconfigure. The two kinds DO
        // have distinct series_names arrays (`['p1'..'p100']` vs
        // `['p99.01'..'p100']`), and the strategy carries the cached
        // ref through unchanged within a kind, so a reference change
        // is a reliable kind-switch signal. (Single-capture and other
        // chart types either don't set series_names or keep the same
        // ref across renders, so this is a no-op for them.)
        const seriesNamesChanged = oldSpec.series_names !== this.spec.series_names;
        // The family band: switching k, or sigma to envelope, leaves the
        // mean line and the experiment as they were and changes only the
        // band, which none of the terms above see.
        const familyBandChanged = familyBandDiffers(oldSpec.familyBand, this.spec.familyBand);
        if (this.echart && (dataChanged || timeDataChanged || multiSeriesChanged || formatChanged || themeChanged || seriesNamesChanged || familyBandChanged)) {
            this._themeVersion = themeVersion;
            this.configureChartByType();
            this._applyEventMarkers({ reconfigured: true });

            // Restore zoom state after re-render (notMerge wipes the
            // dataZoom range). In compare mode each Mithril redraw
            // hands in a fresh spec object and therefore triggers a
            // full reconfigure, which would otherwise clear the user's
            // zoom on the non-source slot. _applyZoom is the single
            // entrypoint for writing the zoom onto echarts; skip when
            // there's no zoom set or we're at default.
            const z = this.chartsState.zoomLevel;
            if (z != null && !(z.start === 0 && z.end === 100)) {
                this._applyZoom(z);
            }
            // Re-arm drag-to-zoom. applyChartOption inside
            // configureChartByType already dispatches takeGlobalCursor,
            // but the subsequent dataZoom restore above can leave
            // echarts' internal cursor state in a stale position
            // (noticeable on heatmaps, where the toolbox rectangle
            // select stops responding). Re-arm unconditionally.
            this.echart.dispatchAction({
                type: 'takeGlobalCursor',
                key: 'dataZoomSelect',
                dataZoomSelectActive: true,
            });
        }
    }

    onremove() {
        if (this.observer) {
            this.observer.disconnect();
        }

        if (this.resizeObserver) {
            this.resizeObserver.disconnect();
        }

        if (this._freezeKeyCleanup) this._freezeKeyCleanup();
        if (this._tooltipClickCleanup) this._tooltipClickCleanup();
        if (this._pinCleanup) this._pinCleanup();
        if (this._compareCursorOff) this._compareCursorOff();
        if (this._compareCursorUnsub) this._compareCursorUnsub();
        if (this._eventsUnsub) this._eventsUnsub();
        if (this._eventBubbleLayer) {
            this._eventBubbleLayer.remove();
            this._eventBubbleLayer = null;
        }

        // Remove ourselves from the charts registry so setZoom's fan-out,
        // resetAll, hasActiveSelection, etc. don't walk a stale entry
        // pointing at a disposed echart.
        this.chartsState.charts.delete(this.chartId);

        if (this.echart) {
            this.echart.dispose();
            this.echart = null;
        }
    }

    view() {
        return m('div.chart');
    }

    /**
     * Dispatch an action to the echart instance if it is initialized.
     */
    dispatchAction(action) {
        if (this.echart) {
            this.echart.dispatchAction(action);
        }
    }

    /**
     * Apply a zoom to THIS chart's echart. The single place that calls
     * dispatchAction({type: 'dataZoom', …}). Called both from the
     * chartsState subscribeZoom callback (when any writer updates the
     * shared zoom) and from the onupdate reconfigure path (where
     * applyChartOption's notMerge wipes the dataZoom component and we
     * need to restore it).
     *
     * Building the payload prefers percentages; falls back to absolute
     * axis values. Passing an undefined field to dispatchAction would
     * clear that slot on the component (which for heatmaps snaps back
     * to the data range), so only populate the pair we actually have.
     */
    _applyZoom(zoom) {
        if (!this.echart) return;
        const payload = { type: 'dataZoom' };
        if (zoom == null) {
            payload.start = 0;
            payload.end = 100;
        } else if (Number.isFinite(zoom.start) && Number.isFinite(zoom.end)) {
            payload.start = zoom.start;
            payload.end = zoom.end;
        } else if (Number.isFinite(zoom.startValue) && Number.isFinite(zoom.endValue)) {
            payload.startValue = zoom.startValue;
            payload.endValue = zoom.endValue;
        } else {
            // No usable zoom info — nothing to apply.
            return;
        }
        // Suppress zoom-event propagation for the duration of this
        // dispatch. dispatchAction synchronously fires a 'datazoom'
        // event on our echart, and for heatmap charts that triggers
        // heatmap.js's downsample-swap listener which calls setOption
        // — THAT can synchronously fire a SECOND datazoom event with
        // a full-range batch payload. Without suppression, that
        // second event re-enters our handler, calls setZoom with
        // {0,100}, and clobbers zoomLevel + fans out a reset to
        // every sibling. The flag makes every inner datazoom event
        // a no-op regardless of payload shape.
        this._suppressZoomEvents = true;
        try {
            this.echart.dispatchAction(payload);
        } finally {
            this._suppressZoomEvents = false;
        }
        this._rescaleYAxis();
    }

    /**
     * Toggle tooltip freeze state. When frozen, the tooltip stays at its
     * current position until unfrozen.
     * @param {boolean} [force] - if provided, set frozen state explicitly
     */
    _toggleTooltipFreeze(force) {
        if (!this.echart) return;
        const freeze = force !== undefined ? force : !this._tooltipFrozen;
        this._tooltipFrozen = freeze;

        if (freeze) {
            // enterable: true so link clicks land on the tooltip instead
            // of passing through to the canvas (which would unfreeze).
            this.echart.setOption({
                tooltip: { triggerOn: 'none', enterable: true },
            });
        } else {
            this.echart.setOption({
                tooltip: { triggerOn: 'mousemove|click', enterable: false },
            });
        }

        const footer = this.domNode.querySelector('.tooltip-freeze-footer');
        if (footer) {
            footer.style.color = freeze ? COLORS.accent : COLORS.fgMuted;
            footer.innerHTML = buildFreezeFooterContent(this);

            // ECharts caches the tooltip wrapper's pointer-events:none and
            // doesn't reapply it when enterable toggles mid-display. Walk
            // up to the wrapper (direct child of chart.domNode) and patch.
            let wrapper = footer.parentElement;
            while (wrapper && wrapper.parentElement !== this.domNode) {
                wrapper = wrapper.parentElement;
            }
            if (wrapper) wrapper.style.pointerEvents = freeze ? 'auto' : '';
        }
    }

    initEchart() {
        if (this.echart) {
            return;
        }

        this.echart = echarts.init(this.domNode);
        // Only log initial chart creation in debug mode
        if (window.location.search.includes('debug')) {
            const startTime = new Date();
            this.echart.on('finished', () => {
                this.echart.off('finished');
                console.log(`Chart ${this.chartId} rendered in ${new Date() - startTime}ms`);
            });
        }

        let timeData = null;
        if (this.spec.data && this.spec.data.length > 0) {
            if (this.spec.data[0] && Array.isArray(this.spec.data[0])) {
                timeData = this.spec.data[0];
            }
        } else if (this.spec.time_data) {
            timeData = this.spec.time_data;
        }

        // Calculate sample interval and minimum zoom percentage
        // Minimum zoom is 5x the sample interval
        if (timeData && timeData.length >= 2) {
            const sampleInterval = timeData[1] - timeData[0]; // in seconds
            const totalDuration = timeData[timeData.length - 1] - timeData[0];
            const minVisibleDuration = sampleInterval * 5;
            // Convert to percentage of total duration
            this.minZoomPercent = Math.max(0.1, (minVisibleDuration / totalDuration) * 100);
        } else {
            this.minZoomPercent = 0.1; // fallback minimum
        }

        // Store chart instance for cleanup and to prevent re-initialization.
        // This Map doubles as the zoom fan-out channel: ChartsState.setZoom
        // iterates it and calls _applyZoom on each registered chart, so
        // no separate subscription is needed on the Chart side (the
        // subscribeZoom API stays for non-chart consumers like future
        // TimeRangeBar-style views).
        this.chartsState.charts.set(this.chartId, this);

        this.configureChartByType();
        this._applyEventMarkers({ reconfigured: true });
        this._eventsUnsub = eventsStore.subscribe(() => {
            this._applyEventMarkers();
        });

        // Match existing zoom state on first mount. Equivalent to
        // replaying the last setZoom against only this chart.
        const existingZoom = this.chartsState.zoomLevel;
        if (existingZoom != null && !(existingZoom.start === 0 && existingZoom.end === 100)) {
            this._applyZoom(existingZoom);
        }

        this.echart.on('datazoom', (event) => {
            // Event bubbles are positioned by data-x; any zoom/pan moves
            // them, so reposition on every datazoom (cheap DOM work).
            this._renderEventBubbles();
            // Reconfigure (applyChartOption → setOption({notMerge:true}))
            // wipes and rebuilds the dataZoom component, which fires a
            // synthetic datazoom event with the default {0,100} range.
            // base.js sets _suppressZoomEvents around that setOption
            // call; short-circuit while it's in flight so the synthetic
            // event doesn't clobber chartsState.zoomLevel with the
            // reset and fan out a full-range snap to every sibling.
            if (this._suppressZoomEvents) {
                return;
            }
            // 'datazoom' events triggered by the user vs dispatched by us have different formats:
            // User-triggered events have a batch property with the details under it.
            // (We don't want to trigger on our own dispatched zoom actions, so this is convenient.)
            if (!event.batch) {
                return;
            }

            const details = event.batch[0];

            let { start, end, startValue, endValue } = details;

            // Toolbox drag-to-zoom sometimes only emits startValue /
            // endValue (absolute axis coords) and omits the percentage
            // pair. Downstream code (TimeRangeBar's Match Selection,
            // onupdate's zoom restore) relies on the percentage form,
            // and in compare mode the absolute-coord fallback is
            // broken because the chart axis is in relative ms but the
            // TimeRangeBar's start_time is wall-clock ms. Derive the
            // percentages from the chart's own time range when missing.
            //
            // The axis time-reference depends on chart style:
            //   - Line compare:   multiSeries[*].timeData (rebased)
            //   - Line single:    spec.data[0] (absolute)
            //   - Heatmap any:    spec.time_data (matches the rendered axis)
            // Pick the widest reference so the percentage math lines up
            // with whatever echarts used to draw the axis.
            if ((start === undefined || Number.isNaN(start))
                && (end === undefined || Number.isNaN(end))
                && startValue !== undefined
                && endValue !== undefined) {
                let td = this.spec.time_data;
                if (!td && Array.isArray(this.spec.multiSeries) && this.spec.multiSeries.length > 0) {
                    td = this.spec.multiSeries.reduce(
                        (a, s) => (s.timeData && s.timeData.length > (a?.length || 0) ? s.timeData : a),
                        this.spec.multiSeries[0].timeData,
                    );
                }
                if (!td && Array.isArray(this.spec.data)) {
                    td = this.spec.data[0];
                }
                if (td && td.length >= 2) {
                    const axisMin = td[0] * 1000;
                    const axisMax = td[td.length - 1] * 1000;
                    const total = axisMax - axisMin;
                    if (total > 0) {
                        start = Math.max(0, Math.min(100, ((startValue - axisMin) / total) * 100));
                        end = Math.max(0, Math.min(100, ((endValue - axisMin) / total) * 100));
                    }
                }
            }

            // Enforce minimum zoom level (5x sample interval)
            const zoomRange = end - start;
            const minZoom = this.minZoomPercent || 0.1;

            if (zoomRange < minZoom) {
                // Zoom is too tight, clamp it
                const center = (start + end) / 2;
                start = Math.max(0, center - minZoom / 2);
                end = Math.min(100, center + minZoom / 2);

                // Adjust if we hit the boundaries
                if (start === 0) {
                    end = Math.min(100, minZoom);
                } else if (end === 100) {
                    start = Math.max(0, 100 - minZoom);
                }

                // Clear startValue/endValue since we're using percentages
                startValue = undefined;
                endValue = undefined;
            }

            // Reject events whose batch exists but carries no usable
            // zoom info (all four fields undefined or NaN). echarts
            // emits these in edge cases — notably when
            // setOption({series:[...]}) re-fires datazoom after a
            // heatmap downsample swap — and without this guard they'd
            // normalize to null, diff as "changed" against an active
            // zoom, and fan out a 0..100% reset to every subscriber.
            const hasPct = Number.isFinite(start) && Number.isFinite(end);
            const hasValues = Number.isFinite(startValue) && Number.isFinite(endValue);
            if (!hasPct && !hasValues) return;

            // Drill-down fan-out guard. While a zoom refetch owns the charts
            // (chartsState._zoomRefine), the user's drag has ALREADY fired and
            // triggered this refetch — so any 'datazoom' now is a reconfigure
            // side-effect, not user intent. A chart reconfigured via notMerge
            // (e.g. a histogram/percentile chart whose series SHAPE changes at a
            // tight window, so applyChartOption can't merge it) wipes and
            // rebuilds its dataZoom and re-fires a synthetic datazoom.
            // _suppressZoomEvents only covers the SYNCHRONOUS setOption window;
            // one that fires a tick later escapes and, via setZoom, fans a
            // spurious window out to every sibling — snapping some charts to a
            // different range than the one you dragged (the "doesn't link" /
            // "snap back" desync, seen in both Grid and Raw). The event's range
            // is whatever the rebuild happens to produce (full {0,100} OR a
            // partial {0,60}), so ignore ALL of them while a drill-down is live.
            if (this.chartsState && this.chartsState._zoomRefine) {
                return;
            }

            // Route the user-initiated zoom through the single
            // chartsState.setZoom writer. Mark `this` as the origin so
            // setZoom's fan-out doesn't dispatch back to us — our
            // echart already has the zoom from the toolbox drag, and
            // re-dispatching to self would cascade through
            // heatmap.js's downsample-swap setOption (the old #822 bug).
            const changed = this.chartsState.setZoom(
                { start, end, startValue, endValue },
                { source: 'local', originChart: this },
            );
            if (changed) m.redraw();
        });

        // Enable drag-to-zoom
        // This requires the toolbox to be enabled. See the comment for the toolbox configuration in base.js for more details.
        this.echart.dispatchAction({
            type: 'takeGlobalCursor',
            key: 'dataZoomSelect',
            dataZoomSelectActive: true,
        });

        // Tooltip freeze: click on chart to freeze, click again to unfreeze.
        // Escape also unfreezes.
        this._tooltipFrozen = false;

        this.echart.getZr().on('click', (e) => {
            // Only freeze when clicking within the plot area, not on legend/title
            if (this.echart.containPixel('grid', [e.offsetX, e.offsetY])) {
                if (!this._tooltipFrozen) {
                    // Stash the cursor's data-coord x for the Add-Event form.
                    // convertFromPixel returns the value in axis units; for
                    // our time x-axis that's wall-clock ms. Stored in ns
                    // for the form (which presents RFC3339 / ns-int).
                    const xMs = this.echart.convertFromPixel(
                        { xAxisIndex: 0 },
                        e.offsetX,
                    );
                    this._frozenAxisNs = Number.isFinite(xMs)
                        ? Math.round(xMs * 1_000_000)
                        : null;
                }
                this._toggleTooltipFreeze();
            }
        });

        // Delegate clicks on the in-tooltip "+ Add Event" link. The
        // tooltip DOM is recreated by echarts on every render, so we
        // intercept at the chart container level rather than binding
        // to the link itself.
        const onTooltipClick = (e) => {
            if (!e.target.closest) return;
            const addLink = e.target.closest('.tooltip-add-event');
            if (addLink) {
                e.preventDefault();
                e.stopPropagation();
                this._openAddEventForm(addLink);
            }
        };
        this.domNode.addEventListener('click', onTooltipClick, true);
        this._tooltipClickCleanup = () => {
            this.domNode.removeEventListener('click', onTooltipClick, true);
        };

        const onEscKey = (e) => {
            if (e.key === 'Escape' && this._tooltipFrozen) {
                e.preventDefault();
                this._toggleTooltipFreeze(false);
            }
        };
        document.addEventListener('keydown', onEscKey, true);
        this._freezeKeyCleanup = () => {
            document.removeEventListener('keydown', onEscKey, true);
        };

        // Double click on a chart -> reset zoom level
        // https://github.com/apache/echarts/issues/18195#issuecomment-1399583619
        this.echart.getZr().on('dblclick', () => {
            this.chartsState.resetAll();
            m.redraw();
        })
    }

    /**
     * Rescale Y-axis to fit visible data when zoomed in on X-axis.
     * Called after every datazoom event and on zoom reset.
     */
    _rescaleYAxis() {
        if (!this.echart) return;

        const style = resolvedStyle(this.spec)
            || resolveStyle(this.spec.opts.type, this.spec.opts.subtype);
        // Only for chart types with a value/log Y-axis
        if (style === 'heatmap' || style === 'histogram_heatmap' || style === 'quantile_heatmap') return;
        // Scatter charts in spectrum mode (full/tail) are rendered as
        // quantile heatmaps; they own no value Y-axis to rescale.
        if (style === 'scatter' && this.spectrumKind) return;

        // In compare-mode overlays, spec.data holds only the baseline's
        // [timeData, valueData]; the experiment values live in
        // spec.multiSeries[1]. Collect all series' (timeData, valueData)
        // pairs so the Y-rescale considers both captures and doesn't
        // clip the higher-valued trace.
        const multi = Array.isArray(this.spec.multiSeries) && this.spec.multiSeries.length > 0
            ? this.spec.multiSeries
            : null;
        const data = this.spec.data;
        const seriesPairs = multi
            ? multi.map((s) => ({ timeData: s.timeData, valueData: s.valueData }))
            : (data && data.length >= 2 && data[0] && data[0].length > 0
                ? (() => {
                    const timeData = data[0];
                    const out = [];
                    for (let i = 1; i < data.length; i++) out.push({ timeData, valueData: data[i] });
                    return out;
                })()
                : []);
        if (seriesPairs.length === 0) return;

        const format = this.spec.opts.format || {};
        const option = this.echart.getOption();
        const isLog = option?.yAxis?.[0]?.type === 'log';
        // A percentile chart on a log axis sets its own min and draws values of
        // 0 or less there (scatter.js, util/log_axis.js).
        const logMin = isLog ? (this._logAxisMin ?? null) : null;

        // When percentile series are pinned, rescale Y to pinned subset only.
        const hasPins = this.pinnedSet && this.pinnedSet.size > 0;
        const labels = this._seriesLabels; // set by scatter chart config

        // If at default zoom and no pins active, restore original bounds
        if (this.chartsState.isDefaultZoom() && !(hasPins && labels)) {
            this.echart.setOption({
                yAxis: { min: logMin, max: this._oobAxisMax ?? null }
            });
            return;
        }

        // Compute visible time range from zoom state. Use the widest
        // series' timeData as the reference (matches what line.js uses
        // for dataZoom).
        const refTimeData = seriesPairs.reduce(
            (a, s) => (s.timeData.length > a.length ? s.timeData : a),
            seriesPairs[0].timeData,
        );
        const zoom = this.chartsState.zoomLevel;

        let visibleMinMs, visibleMaxMs;
        if (!zoom) {
            visibleMinMs = refTimeData[0] * 1000;
            visibleMaxMs = refTimeData[refTimeData.length - 1] * 1000;
        } else if (zoom.startValue !== undefined && zoom.endValue !== undefined) {
            visibleMinMs = zoom.startValue;
            visibleMaxMs = zoom.endValue;
        } else {
            const totalMinMs = refTimeData[0] * 1000;
            const totalMaxMs = refTimeData[refTimeData.length - 1] * 1000;
            const totalRange = totalMaxMs - totalMinMs;
            visibleMinMs = totalMinMs + (zoom.start / 100) * totalRange;
            visibleMaxMs = totalMinMs + (zoom.end / 100) * totalRange;
        }

        // Scan each series' data for min/max Y in visible range.
        // When percentile series are pinned, only consider pinned series
        // (legacy spec.data path — multiSeries doesn't carry labels).
        let yMin = Infinity;
        let yMax = -Infinity;

        for (let pairIdx = 0; pairIdx < seriesPairs.length; pairIdx++) {
            if (hasPins && labels) {
                const name = labels[pairIdx];
                if (name && !this.pinnedSet.has(name)) continue;
            }
            const { timeData, valueData } = seriesPairs[pairIdx];
            for (let i = 0; i < timeData.length; i++) {
                const tMs = timeData[i] * 1000;
                if (tMs < visibleMinMs) continue;
                if (tMs > visibleMaxMs) break;
                let y = valueData[i];
                // On a log axis a value of 0 or less is drawn at the chart's
                // floor, or not at all when it has none.
                if (isLog && Number.isFinite(y) && y <= 0) y = logMin ?? NaN;
                if (y !== null && y !== undefined && !isNaN(y)) {
                    if (y < yMin) yMin = y;
                    if (y > yMax) yMax = y;
                }
            }
        }

        if (yMin === Infinity || yMax === -Infinity) return;

        // Handle flat line (all same value)
        if (yMin === yMax) {
            const pad = yMin !== 0 ? Math.abs(yMin * 0.1) : 1;
            yMin -= pad;
            yMax += pad;
        }

        // Add padding — multiplicative for log scale, additive for linear
        let newMin, newMax;
        if (isLog) {
            newMin = yMin / 1.2;
            newMax = yMax * 1.2;
        } else {
            const padding = (yMax - yMin) * 0.05;
            newMin = yMin - padding;
            newMax = yMax + padding;
        }

        // Cap axis max: OOB band takes priority, then range ceiling, then padded max
        let yAxisMax;
        if (this._oobAxisMax) {
            yAxisMax = this._oobAxisMax;
        } else if (format.range?.max != null) {
            yAxisMax = Math.min(newMax, format.range.max);
        } else {
            yAxisMax = newMax;
        }
        this.echart.setOption({
            yAxis: {
                min: newMin,
                max: yAxisMax,
            }
        });
    }

    _chartScope() {
        const o = this.spec?.opts || {};
        return { source: o.source, node: o.node, instance: o.instance };
    }

    // Map an event's absolute timestamp (ns) onto this chart's x axis (ms).
    // Compare-mode specs draw a relative axis and carry the capture anchor
    // as `eventTimeOriginSec` (compare.js); everything else is absolute.
    _eventAxisMs(ns) {
        const originSec = this.spec?.eventTimeOriginSec;
        const ms = ns / 1_000_000;
        return Number.isFinite(originSec) ? ms - originSec * 1000 : ms;
    }

    _applyEventMarkers({ reconfigured = false } = {}) {
        if (!this.echart) return;

        if (reconfigured) {
            // Capture the chart-style module's markLine BEFORE we overlay
            // events on it. Several chart configurators (scatter's OOB
            // separator, etc.) set series[0].markLine; we need to preserve
            // them across event re-renders. Refresh on every reconfigure
            // since the underlying data / chart type may change.
            const opt = this.echart.getOption();
            const ml = opt?.series?.[0]?.markLine;
            this._chartStyleMarkLineSnapshot = ml ? JSON.parse(JSON.stringify(ml)) : null;
        }

        // Outside Notebook/Report: no event markers at all (the base
        // chart-style markLine, e.g. scatter's OOB separator, is still
        // preserved via the empty-eventData merge below).
        const visible = isEventDisplayAllowed()
            ? eventsStore.filterForChart({
                chartId: this.chartId,
                scope: this._chartScope(),
            })
            : [];
        // Range bands are drawn as HTML by _renderEventBubbles, not here:
        // see event_markers.js::buildRangeSpans for why not a markArea.
        const eventMarkLine = buildMarkLine(visible, (ns) => this._eventAxisMs(ns));
        const opt = this.echart.getOption();
        const seriesArr = Array.isArray(opt?.series) ? opt.series : [];
        if (seriesArr.length === 0) return;

        const baseMl = this._chartStyleMarkLineSnapshot;
        const baseData = Array.isArray(baseMl?.data) ? baseMl.data : [];
        const eventData = eventMarkLine ? eventMarkLine.data : [];
        const mergedData = baseData.concat(eventData);

        // Use the chart-style markLine's config as the base when present;
        // event-only markLines fall back to buildMarkLine's defaults.
        const merged = baseMl
            ? { ...baseMl, data: mergedData }
            : (eventMarkLine ? { ...eventMarkLine, data: mergedData } : { data: [] });

        this.echart.setOption({ series: [{ markLine: merged }] });
        this._renderEventBubbles();
    }

    // Render one persistent HTML description tag per visible event in a
    // layer above the plot grid (off the canvas data area, so it never
    // collides with the hover tooltip). Re-run on every render / zoom /
    // resize since each tag is positioned by its event's data-x.
    _renderEventBubbles() {
        if (!this.echart || !this.domNode) return;

        // Only the curated Notebook/Report views show events. Elsewhere,
        // tear down any existing layer and bail.
        if (!isEventDisplayAllowed()) {
            if (this._eventBubbleLayer) {
                this._eventBubbleLayer.remove();
                this._eventBubbleLayer = null;
            }
            return;
        }

        let layer = this._eventBubbleLayer;
        if (!layer) {
            layer = document.createElement('div');
            layer.className = 'event-bubble-layer';
            this.domNode.appendChild(layer);
            this._eventBubbleLayer = layer;
        }
        layer.textContent = '';

        const visible = eventsStore.filterForChart({
            chartId: this.chartId,
            scope: this._chartScope(),
        });
        if (visible.length === 0) return;

        const grid = this.echart.getModel()?.getComponent('grid', 0);
        const rect = grid?.coordinateSystem?.getRect?.();
        if (!rect) return;
        const left = rect.x;
        const right = rect.x + rect.width;

        // Range bands first, so the tags stack above them in the layer.
        // Each spans the plot grid's full height between its two axis
        // positions, clipped to the grid; a band wholly outside the zoom
        // window is skipped like a tag would be.
        const spans = buildRangeSpans(visible, (ns) => this._eventAxisMs(ns)) || [];
        for (const s of spans) {
            const x0 = this.echart.convertToPixel({ xAxisIndex: 0 }, s.startMs);
            const x1 = this.echart.convertToPixel({ xAxisIndex: 0 }, s.endMs);
            if (!Number.isFinite(x0) || !Number.isFinite(x1)) continue;
            const bx0 = Math.max(left, Math.min(x0, x1));
            const bx1 = Math.min(right, Math.max(x0, x1));
            if (bx1 <= bx0) continue;
            const band = document.createElement('div');
            band.className = 'event-range-band';
            band.style.left = bx0 + 'px';
            band.style.width = (bx1 - bx0) + 'px';
            band.style.top = rect.y + 'px';
            band.style.height = rect.height + 'px';
            // No title: the band is pointer-events:none so the data tooltip
            // works through it; the tag carries the description.
            layer.appendChild(band);
        }

        for (const e of visible) {
            if (!Number.isFinite(e.timestamp)) continue;
            const tsMs = this._eventAxisMs(e.timestamp);
            const px = this.echart.convertToPixel({ xAxisIndex: 0 }, tsMs);
            // Hide tags whose event is scrolled out of the zoom window.
            if (!Number.isFinite(px) || px < left - 1 || px > right + 1) continue;

            const tag = document.createElement('div');
            tag.className = 'event-bubble-tag';
            tag.style.left = px + 'px';
            // Sit just above the hairline's top (the plot-grid top);
            // the CSS translateY(-100%) grows the tag upward + a 4px gap.
            tag.style.top = (rect.y - 4) + 'px';
            // A range event's tag carries its length so the band it
            // anchors is readable without hovering.
            const label = e.description || '(no description)';
            tag.textContent = isRangeEvent(e) ? `${label} (${formatDuration(e.duration_ns)})` : label;
            tag.title = e.description || '';
            tag.addEventListener('click', (ev) => {
                ev.stopPropagation();
                const r = tag.getBoundingClientRect();
                openEventInfo({
                    anchorPoint: { x: r.left + r.width / 2, y: r.top },
                    event: e,
                    onDelete: isEventEditingAllowed()
                        ? () => eventsStore.remove({
                            timestamp: e.timestamp,
                            description: e.description,
                        })
                        : null,
                });
            });
            layer.appendChild(tag);
        }
    }

    _openAddEventForm(anchorEl) {
        if (!isEventEditingAllowed()) return;
        const opts = this.spec?.opts || {};
        openEventForm({
            anchorEl,
            prefill: {
                timestamp_ns: this._frozenAxisNs,
                source: opts.source || '',
                node: opts.node || '',
                instance: opts.instance || '',
                chart_id: this.chartId || '',
            },
            onSubmit: (event) => {
                eventsStore.add(event);
                this._teardownFreezeAndAxisPointer();
            },
        });
    }

    // Drop freeze, hide tooltip, and clear the axis-pointer hairline.
    // Runs once synchronously and once on the next frame because the
    // tooltip option update needs a paint to flush — without the rAF
    // pass, the axis-pointer line leaves a residual ghost after the
    // popover unmounts and exposes the chart again.
    _teardownFreezeAndAxisPointer() {
        const tearDown = () => {
            if (this._tooltipFrozen) this._toggleTooltipFreeze(false);
            this.dispatchAction({ type: 'hideTip' });
            this.dispatchAction({ type: 'updateAxisPointer', currTrigger: 'leave' });
        };
        tearDown();
        requestAnimationFrame(tearDown);
    }

    configureChartByType() {
        // Use explicit style (query explorer), resolved style (from query result),
        // or infer from metric type/subtype before data arrives.
        const style = resolvedStyle(this.spec)
            || resolveStyle(this.spec.opts.type, this.spec.opts.subtype);

        // Only the scatter configurators set a log floor; a chart that
        // switches to another style must not keep the last one.
        this._logAxisMin = null;

        // Clean up heatmap DOM legend bar when switching to a different chart type
        // (e.g. heatmap-mode toggle off). The legend lives inside chart.domNode
        // now, so clear it from the same scope. Scatter charts in spectrum mode
        // render as a quantile heatmap and own a legend bar too.
        const ownsLegendBar =
            style === 'histogram_heatmap'
            || style === 'heatmap'
            || style === 'quantile_heatmap'
            || (style === 'scatter' && this.spectrumKind);
        if (!ownsLegendBar) {
            this.domNode?.querySelector('.heatmap-legend-bar')?.remove();
            // Also detach the heatmap configurators' `finished` listener
            // — without this it stays attached to the echart instance
            // and re-creates the legend bar on the next render after a
            // style swap (e.g. heatmap-mode toggled off).
            if (this._legendFinishedFn && this.echart) {
                this.echart.off('finished', this._legendFinishedFn);
                this._legendFinishedFn = null;
            }
        }
        // The spectrum controls only belong on scatter charts.
        if (style !== 'scatter') {
            this.domNode?.querySelector('.spectrum-controls')?.remove();
        }
        // The "Raw count" toggle only belongs on histogram_heatmap.
        if (style !== 'histogram_heatmap') {
            this.domNode?.querySelector('.histogram-toggle')?.remove();
        }
        if (style !== 'line') {
            this.domNode?.querySelector('.total-toggle')?.remove();
        }

        // Handle different chart types by delegating to specialized modules
        if (style === 'line') {
            configureLineChart(this, this.spec, this.chartsState);
        } else if (style === 'heatmap') {
            configureHeatmap(this, this.spec, this.chartsState);
        } else if (style === 'histogram_heatmap') {
            configureHistogramHeatmap(this, this.spec, this.chartsState);
        } else if (style === 'quantile_heatmap') {
            configureQuantileHeatmap(this, this.spec, this.chartsState);
        } else if (style === 'scatter') {
            configureScatterChart(this, this.spec, this.chartsState);
        } else if (style === 'multi') {
            configureMultiSeriesChart(this, this.spec, this.chartsState);
        } else {
            throw new Error(`Unknown chart style: ${style}`);
        }

        // Compact layout for cgroup paired charts: same grid for both, and no
        // echarts legend (the pair draws its own)
        if (this.spec.compactGrid && this.echart) {
            this.echart.setOption({
                grid: { top: '20' },
                legend: { show: false },
            });
        }
    }
}