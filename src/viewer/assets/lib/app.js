// app.js — Shared dashboard logic for both server and WASM viewers.
// Exports initDashboard(config) which sets up state and mounts the Mithril router.

import { ChartsState } from './charts/chart.js';
import { ChartView } from './ui/chart_view.js';
import { QueryExplorer, SingleChartView } from './features/explorers.js';
import { CgroupSelector, seedSelectedCgroups, selectedCgroupSelection, loadCgroupGroups, clearCgroupGroups } from './features/cgroup_selector.js';
import { GpuSelector } from './features/gpu_selector.js';
import globalColorMapper from './charts/util/colormap.js';
import { TopNav, Sidebar, countCharts, formatSize } from './ui/layout.js';
import { collectGroupPlots, baseRoute, sectionCompares, defaultLandingRoute } from './features/group_utils.js';
import { CpuTopology } from './features/topology.js';
import { executePromQLRangeQuery, currentMetadata, pinTimeRange, defaultRangeFor, applyResultToPlot, fetchHeatmapsForGroups, substituteCgroupPattern, processDashboardData, clearMetadataCache, clearDisplayTiles, setStepOverride, getStepOverride, setSelectedNode, setSelectedInstance, getSelectedNode, setSelectedGpus, getSelectedGpus, injectLabel, setDisplayMode, getDisplayMode, setRangeOverride, getRangeOverride, clampRangeToExtent, sameExtent, singleInstantNotice, nativeInterval, stepAtLeast, CAPTURE_BASELINE, CAPTURE_EXPERIMENT, listCaptures, captureMetadata, clearCaptureMemo } from './data.js';

// Opt line-ish charts into display (boxplot decimation) mode: they fetch the
// decimated boxplot binary instead of the full native-resolution JSON matrix.
setDisplayMode(true);
import { reportStore, notebookStore, loadedSelectionStore, persistNotebook, setStorageScope, loadPayloadIntoStore, NotebookView, ReportView, LoadedSelectionView, setChartToggle as setChartToggleInStore, setAnchor, setFamily } from './selection/selection.js';
import { SaveModal, notify } from './ui/overlays.js';
import { ViewerApi } from './viewer_api.js';
import { createSystemInfoView, createMetadataView, renderCgroupSection, cgroupDiscover } from './sections/section_views.js';
import { buildTopNavAttrs, createMainComponent } from './ui/navigation.js';
import { initTheme } from './ui/theme.js';
import { readViewState, writeViewState, clearViewState } from './ui/url_state.js';
import { captureContext, eventsFromFileMetadata } from './events/capture_events.js';
import { isHistogramPlot } from './charts/metric_types.js';
import { renderServiceSection, createServiceRoutes } from './features/service.js';
import { MetricBrowserView } from './features/metric_browser.js';
import { createSourceRoutes } from './features/source_routes.js';
import { createGroupComponent, getCachedSectionMeta, buildClientOnlySectionView, captureQueries } from './viewer_core.js';
import { renderSectionNotes } from './sections/section_notes.js';
import { contentFor, CLIENT_SECTIONS } from './ui/client_views.js';
import {
    createSectionCacheState,
    storeSectionResponse,
    storeSharedSections,
    getSections,
    withSharedSections,
    clearSectionResponses,
    clearNonServiceResponses,
    resetSectionCacheState,
    setSectionCacheLimit,
    pinSectionKey,
} from './sections/section_cache.js';

let activeSectionRoute = null;

// Captured at mount-time from the HTML <title> so we can fall back to
// it when neither section nor filename is known yet (e.g. initial load).
const DEFAULT_DOCUMENT_TITLE = (typeof document !== 'undefined' && document.title) || 'Rezolus';

// Update browser tab title to reflect the active section + loaded file
// so pasted URLs (e.g. .../viewer/?demo=vllm.dendro#/gpu) preview
// usefully in link-unfurling and tab strips.
const updateDocumentTitle = (sectionKey) => {
    if (typeof document === 'undefined') return;
    const section = getCachedSections().find(s => s.route === `/${sectionKey}`);
    const sectionName = section?.name;
    const filename = fileMetadata?.filename;
    if (sectionName && filename) {
        document.title = `${sectionName} (${filename}) — Rezolus`;
    } else if (sectionName) {
        document.title = `${sectionName} — Rezolus`;
    } else if (filename) {
        document.title = `${filename} — Rezolus`;
    } else {
        document.title = DEFAULT_DOCUMENT_TITLE;
    }
};
let systemInfoData = null;
let fileChecksum = null;
let fileMetadata = null;
let nodeList = [];
let nodeVersions = {};
let selectedNode = null;
let gpuList = [];          // GPU ids present in the recording (e.g. [0, 1])
let selectedGpus = [];     // selected {vendor, id} GPUs filtering the GPU section, [] = all
let gpuEntries = [];       // available {vendor, id} GPUs, from the section metadata
let serviceInstances = {};
let selectedInstances = {};
// The cgroup selection the section's queries take (cgroup_selection.js's
// resolveCgroupSelection), or null.
let activeCgroupPattern = null;
let heatmapEnabled = false;
let heatmapLoading = false;
const heatmapDataCache = new Map();
const chartsState = new ChartsState();
let currentGranularity = null;
const sectionCacheState = createSectionCacheState();
// Cache limit: overview (pinned) + active route + one look-ahead. Keeps
// memory bounded on the static-site WASM viewer where each section body
// can be MB-scale.
setSectionCacheLimit(sectionCacheState, 3);
pinSectionKey(sectionCacheState, 'overview');
const sectionResponseCache = sectionCacheState.responses;
const cacheSectionResponse = (section, data) =>
    storeSectionResponse(sectionCacheState, section, data);
const bootstrapSharedSections = (sections) =>
    storeSharedSections(sectionCacheState, sections);
const withCachedSections = (data) => withSharedSections(sectionCacheState, data);
const getCachedSections = () => getSections(sectionCacheState);

let compareMode = false;
let reportMode = false;
let experimentAttached = false;
let experimentSystemInfo = null;
let experimentDurationMs = null;
let experimentFilename = null;
// {start, end, step} in PromQL-native seconds, cached at compare-mode
// entry so every CompareChartWrapper skips its per-chart
// ViewerApi.getMetadata round-trip. Cleared on detach.
let experimentQueryRange = null;
export const getExperimentQueryRange = () => experimentQueryRange;

// Optional display aliases for the two captures, threaded in via
// initDashboard when the CLI was launched with `alias=path` or the
// static-site WASM Viewer had set_alias() called on it. null means
// "no alias set, UI falls back to the capture id (baseline / experiment)".
let baselineAlias = null;
let experimentAlias = null;
export const getBaselineAlias = () => baselineAlias;
export const getExperimentAlias = () => experimentAlias;

// Every attached capture as `[{id, alias}]`, for the compare badge to list
// N (not just baseline + experiment). Populated from `/api/v1/captures`
// whenever compare mode is (re)established; empty otherwise.
let compareCaptures = [];
// Each call takes a generation so a slow fill from an earlier compare
// session (attach A, detach, attach B) cannot land on top of the current
// one and hand B's anchors A's events.
let refreshGen = 0;
const refreshCompareCaptures = async () => {
    const gen = ++refreshGen;
    captureContext.clear();
    if (!compareMode) {
        compareCaptures = [];
        return;
    }
    let capturesListed = false;
    try {
        const caps = await listCaptures();
        if (gen !== refreshGen) return;
        compareCaptures = Array.isArray(caps) ? caps : [];
        capturesListed = true;
    } catch (e) {
        // Falling back leaves the badge on its A/B rendering, which looks
        // deliberate rather than degraded — so say what happened. An N-way
        // archive silently showing two of its arms is the confusing case.
        console.warn('compare badge: could not list captures', e);
        compareCaptures = [];
    }
    // Each capture's file events and recording start, for anchors that
    // name an event kind (events/capture_events.js). Read from the FILE
    // (`file_metadata`), not the editable events store, which is the
    // baseline's list and may be overridden by a persisted notebook. Both
    // backends answer these per capture id. The two A/B slots are always
    // covered even when the captures list could not be fetched. The
    // metadata goes through the per-view memo, so the charts' N-way fetch
    // finds every capture's range already answered.
    const ids = new Set(compareCaptures.map((c) => c.id).filter(Boolean));
    ids.add(CAPTURE_BASELINE);
    ids.add(CAPTURE_EXPERIMENT);
    await Promise.all([...ids].map(async (id) => {
        const [fm, meta] = await Promise.all([
            ViewerApi.getFileMetadata(id).catch(() => null),
            captureMetadata(id).catch(() => null),
        ]);
        if (gen !== refreshGen) return;
        if (!fm && !meta) return;
        const data = meta?.data ?? meta;
        const startSec = Number(data?.minTime ?? data?.min_time);
        captureContext.set(id, {
            events: eventsFromFileMetadata(fm),
            startSec: Number.isFinite(startSec) ? startSec : null,
        });
    }));
    if (gen !== refreshGen) return;
    // Link anchors for named arms wait for the registry: a link naming an
    // arm this archive does not have must not leave a key in the notebook
    // (and, from there, in every later link).
    if (pendingLinkAnchors) {
        const known = new Set([...ids]);
        for (const [id, v] of Object.entries(pendingLinkAnchors)) {
            if (known.has(id)) setAnchor(id, v);
            else if (!capturesListed) console.warn(`[anchor] the captures list is unavailable; ignoring anchor.${id}`);
            else console.warn(`[anchor] "${id}" is not a capture of this archive; ignoring anchor.${id}`);
        }
        pendingLinkAnchors = null;
        writeViewState({ anchors: notebookStore.anchors || {} });
    }
    m.redraw();
};
// Anchors a link named for captures other than the two A/B slots, applied
// once the registry has listed the archive's arms.
let pendingLinkAnchors = null;

// Compare-mode per-chart toggles + anchors live in `notebookStore` so
// they persist across page reloads. See selection_migration.js for the
// schema. The accessors below read-through to the store.

let liveMode = false;
// An opened archive file that was not finalized when opened (server viewer
// only). It refreshes as live mode does but keeps the file-mode UI: its
// label, its range params, its A/B compare.
let following = false;
let recording = false;
let onStartRecording = null;
let onStopRecording = null;
let onSaveCapture = null;
let onUploadParquet = null;
let onRefresh = null;
let liveRefreshInterval = null;

let Main;
let SystemInfoView;
let MetadataView;
let Group;

const initComponents = () => {
    Group = createGroupComponent(() => ({
        chartsState, heatmapEnabled, heatmapLoading, heatmapDataCache,
        compareMode,
        toggles: notebookStore.chartToggles || {},
        setChartToggle,
        anchors: notebookStore.anchors || { baseline: 0, experiment: 0 },
        family: notebookStore.family || null,
        experimentQueryRange,
        baselineAlias,
        experimentAlias,
        activeCgroupPattern,
    }));

    SystemInfoView = createSystemInfoView({
        CpuTopology,
        formatBytes: formatSize,
    });

    MetadataView = createMetadataView();
};

// Tries the structured duration_ms field first; falls back to
// max_time - min_time. Returns null when neither is available.
const durationFromFileMetadata = (fileMeta) => {
    if (!fileMeta) return null;
    if (typeof fileMeta.duration_ms === 'number') return fileMeta.duration_ms;
    if (typeof fileMeta.maxTime === 'number' && typeof fileMeta.minTime === 'number') {
        return fileMeta.maxTime - fileMeta.minTime;
    }
    if (typeof fileMeta.max_time === 'number' && typeof fileMeta.min_time === 'number') {
        return fileMeta.max_time - fileMeta.min_time;
    }
    return null;
};

// /api/v1/metadata returns minTime/maxTime in PromQL-native seconds
// (same scale as plot.data[0] timestamps). Returns null when the
// response shape doesn't include a recognisable time range.
const queryRangeFromMeta = (meta) => {
    const data = meta?.data ?? meta;
    const minT = data?.minTime ?? data?.min_time ?? data?.start_time;
    const maxT = data?.maxTime ?? data?.max_time ?? data?.end_time;
    if (minT == null || maxT == null) return null;
    const start = Number(minT);
    const end = Number(maxT);
    if (!Number.isFinite(start) || !Number.isFinite(end) || end <= start) return null;
    const interval = nativeInterval(data);
    return {
        start, end,
        step: stepAtLeast(interval, (end - start) / 500),
        // Native sampling step, so the compare-mode boxplot fetch can decimate
        // the experiment onto the SAME grid as the baseline (see
        // fetchExperimentResult). Distinct from `step`, which targets ~500
        // points for the plain matrix fetch.
        interval,
    };
};

const attachExperiment = async (file) => {
    const sysinfo = await ViewerApi.attachExperiment(file);
    // The capture list and the experiment slot's range just changed, and
    // refreshCompareCaptures below reads both through the memo, so the
    // caches go first (clearViewerCaches drops the memo with the rest).
    clearViewerCaches();
    const [expFileMeta, expMeta] = await Promise.all([
        ViewerApi.getFileMetadata(CAPTURE_EXPERIMENT).catch(() => null),
        captureMetadata(CAPTURE_EXPERIMENT).catch(() => null),
    ]);
    experimentSystemInfo = sysinfo || null;
    experimentDurationMs = durationFromFileMetadata(expFileMeta);
    experimentQueryRange = queryRangeFromMeta(expMeta);
    // Prefer server-stamped filename (works in both file-drop and CLI paths);
    // fall back to the dropped File's name.
    experimentFilename = (expMeta?.data?.filename)
        || (file && file.name)
        || (expFileMeta && (expFileMeta.filename || expFileMeta.file_name))
        || null;
    experimentAlias = expMeta?.data?.alias || null;
    experimentAttached = true;
    compareMode = true;
    refreshCompareCaptures();
    warnSingleInstant();

    applyMultiNodeInfo(expFileMeta);

    // Clamp a stale anchor when the newly-attached experiment is
    // shorter than the previously-saved offset. Avoids a chart starting
    // past the end of its data.
    const anchors = notebookStore.anchors || { baseline: 0, experiment: 0 };
    // An anchor that names an event kind is resolved per capture and is
    // never clamped; only a numeric offset can point past the data.
    if (experimentDurationMs != null
        && typeof anchors.experiment === 'number'
        && anchors.experiment > experimentDurationMs) {
        setAnchor(CAPTURE_EXPERIMENT, experimentDurationMs);
        console.info(
            `[compare] experiment anchor clamped to ${experimentDurationMs}ms to fit capture duration`,
        );
    }

    m.redraw();
};

const detachExperiment = async () => {
    try { await ViewerApi.detachExperiment(); }
    catch (err) { console.warn('[compare] detachExperiment failed; server may leak a temp file', err); }
    experimentSystemInfo = null;
    experimentDurationMs = null;
    experimentFilename = null;
    experimentQueryRange = null;
    experimentAlias = null;
    experimentAttached = false;
    compareMode = false;
    compareCaptures = [];
    // A fill still in flight from the compare session that just ended must
    // not repopulate the context or write anchors after this clear.
    refreshGen++;
    captureContext.clear();

    applyMultiNodeInfo(null);
    clearViewerCaches();
    warnSingleInstant();
    m.redraw();
};

// Replace the currently attached experiment with a new recording. Unlike
// detachExperiment + attachExperiment, this preserves compareMode across
// the transition so the UI doesn't bounce back to single-capture mode.
const loadExperiment = async (file) => {
    if (experimentAttached) {
        try { await ViewerApi.detachExperiment(); } catch (_) { /* best effort */ }
    }
    await attachExperiment(file);
};

const setChartToggle = (chartId, key, value) => {
    setChartToggleInStore(chartId, key, value);
};

const clearViewerCaches = () => {
    // Drop responses only — keep the bootstrapped nav list. Section
    // payloads no longer embed `sections`, so it can't be recovered
    // by reloading.
    clearSectionResponses(sectionCacheState);
    invalidateLoads();
    heatmapDataCache.clear();
    chartsState.clear();
    clearCaptureMemo();
    clearCgroupGroups();
};

const applyMultiNodeInfo = (experimentFileMetadata = null) => {
    const previousSelection = selectedNode;

    nodeList = [];
    nodeVersions = {};
    selectedNode = null;
    serviceInstances = {};
    selectedInstances = {};

    if (!fileMetadata) {
        setSelectedNode(null);
        return;
    }

    // In compare mode, the dropdown shows the union of nodes from
    // both captures. If the user picks a node that only exists on one
    // side, that side renders empty rather than silently fanning out
    // across all nodes — see buildEffectiveQuery's node injection on
    // the cross-capture path.
    const baselineNodes = fileMetadata.nodes || [];
    const experimentNodes = experimentFileMetadata?.nodes || [];
    const seen = new Set();
    nodeList = [...baselineNodes, ...experimentNodes].filter((n) => {
        if (seen.has(n)) return false;
        seen.add(n);
        return true;
    });
    nodeVersions = fileMetadata.node_versions || {};
    serviceInstances = fileMetadata.service_instances || {};

    if (nodeList.length > 0) {
        const pinned = fileMetadata.pinned_node;
        const defaultNode = (pinned && nodeList.includes(pinned)) ? pinned : nodeList[0];
        // Preserve the user's prior selection if it survives the union
        // (e.g. attach/detach on the experiment side shouldn't reset).
        const next = (previousSelection && nodeList.includes(previousSelection))
            ? previousSelection
            : defaultNode;
        selectedNode = next;
        setSelectedNode(next);
    } else {
        setSelectedNode(null);
    }

    for (const source of Object.keys(serviceInstances)) {
        selectedInstances[source] = null;
    }
};

// `cgroupPattern` replaces the selector's selection for this load: an
// expanded chart passes the link's selection, since it mounts no selector.
// It may be a function of the section's data that resolves to the selection,
// for a selection that needs the section's scope to resolve.
// Section loads in flight, by section. A section loaded with `early` is
// cached, and drawn, before its histogram queries land. A load caches
// only while its generation is current: clearing the section cache, or
// `invalidateSectionLoad`, makes every load then in flight stale, so a
// change of step, node or file is not overwritten by a load that started
// before it.
const sectionLoads = new Map();
// Heatmap fetches in flight, by route: a second request for the same
// route waits on the first.
const heatmapFetches = new Map();
let loadGeneration = 0;
const sectionGenerations = new Map();
const generationOf = (section) => `${loadGeneration}:${sectionGenerations.get(section) || 0}`;
const invalidateLoads = () => {
    loadGeneration++;
    sectionLoads.clear();
    heatmapFetches.clear();
};
const invalidateSectionLoad = (section) => {
    sectionGenerations.set(section, (sectionGenerations.get(section) || 0) + 1);
    sectionLoads.delete(section);
    heatmapFetches.delete(`/${section}`);
};
// Invalidate the loads and heatmap fetches of the sections `pred` accepts,
// for a change (node, GPU) that leaves the service sections' caches.
const invalidateLoadsWhere = (pred) => {
    for (const section of [...sectionLoads.keys()]) {
        if (pred(section)) invalidateSectionLoad(section);
    }
    for (const route of [...heatmapFetches.keys()]) {
        if (pred(route.slice(1))) invalidateSectionLoad(route.slice(1));
    }
};
const sectionLoadSettled = (section) =>
    (sectionLoads.get(section) || Promise.resolve()).catch(() => {});

const loadSection = (section, opts = {}) => {
    if (sectionLoads.has(section)) return sectionLoads.get(section);
    if (sectionResponseCache[section]) return Promise.resolve(sectionResponseCache[section]);
    const load = fetchSection(section, opts).finally(() => {
        if (sectionLoads.get(section) === load) sectionLoads.delete(section);
    });
    sectionLoads.set(section, load);
    return load;
};

// `early`: draw the section once its counter and gauge charts have data
// (see `processDashboardData`'s `onPrimary`). Only the section route asks
// for it; a single-chart view copies its plot when it first draws.
const fetchSection = async (section, { cgroupPattern = activeCgroupPattern, early = false } = {}) => {
    const generation = generationOf(section);
    const current = () => generationOf(section) === generation;

    const data = await ViewerApi.getSection(section);
    if (!data) return null;

    // Pick up the GPU id list from the GPU view's metadata so the GPU selector
    // dropdown can be populated.
    const gpuSel = data.metadata?.gpu_selector;
    if (gpuSel?.enabled && Array.isArray(gpuSel.ids)) {
        gpuList = gpuSel.ids.slice();
        // `gpus` carries the (vendor, id) pairs the selector filters on. Older
        // recordings have only `ids`; the selector falls back to those.
        gpuEntries = Array.isArray(gpuSel.gpus) ? gpuSel.gpus.slice() : [];

        // The list is only known now, so this is where a selection seeded
        // from the link is checked. A GPU this recording does not have would
        // filter every chart to nothing; drop it, say so, fix the link.
        if (selectedGpus.length > 0) {
            // Resolve each selection to the recording's own entry, so the
            // vendor that ends up in the query is the recording's (a link
            // may say `nvidia:0` where this recording's sampler set no
            // vendor; keeping `nvidia` would filter every chart to nothing).
            const resolve = (g) => {
                if (gpuEntries.length > 0) {
                    const matches = gpuEntries.filter((x) => String(x.id) === String(g.id)
                        && (g.vendor == null || x.vendor == null || String(x.vendor) === String(g.vendor)));
                    if (matches.length === 0) return null;
                    // A bare id that matches several vendors stays id-only
                    // (the filter handles that form) rather than picking one
                    // vendor by array order.
                    if (matches.length > 1) return { vendor: null, id: String(g.id) };
                    const e = matches[0];
                    return { vendor: e.vendor != null ? String(e.vendor) : null, id: String(e.id) };
                }
                return gpuList.some((id) => String(id) === String(g.id))
                    ? { vendor: null, id: String(g.id) }
                    : null;
            };
            const resolved = selectedGpus.map((g) => [g, resolve(g)]);
            const dropped = resolved.filter(([, r]) => !r)
                .map(([g]) => (g.vendor != null ? `${g.vendor}:${g.id}` : String(g.id)));
            const kept = resolved.map(([, r]) => r).filter(Boolean);
            const changed = dropped.length > 0
                || kept.some((r, i) => r.vendor !== (selectedGpus[i].vendor ?? null));
            if (dropped.length > 0) {
                console.warn(`[gpu] dropping selection not in this recording: ${dropped.join(', ')}`);
            }
            if (changed) {
                selectedGpus = kept;
                setSelectedGpus(kept);
                writeViewState({ gpu: kept });
            }
        }
    }

    // Show the section once its counter and gauge charts have data; the
    // histogram charts show as loading until theirs land. Compare mode
    // waits for every chart: each fetches its experiment when it mounts.
    const selection = typeof cgroupPattern === 'function' ? await cgroupPattern(data) : cgroupPattern;
    const processedData = await processDashboardData(data, selection, `/${section}`, {
        onPrimary: (!early || compareMode) ? null : (partial) => {
            if (!current()) return;
            cacheSectionResponse(section, partial);
            m.redraw();
        },
    });
    if (!current()) return processedData;
    const cached = cacheSectionResponse(section, processedData);

    // A link range still waiting for the recording's extent: clamp it now
    // that a section is loaded and nothing initial is in flight. Only the
    // first section to land takes it.
    if (_pendingLinkClamp) {
        const link = _pendingLinkClamp;
        _pendingLinkClamp = null;
        baselineRange().then(async (full) => {
            const clamped = clampLinkRange(link, full);
            if (clamped === null) await applyDisplayWindow(null);
            else if (clamped && (clamped.start !== link.from || clamped.end !== link.to)) {
                await applyDisplayWindow(clamped);
            }
        }).catch(() => {});
    }
    return cached;
};

const preloadSections = (allSections) => {
    // Intentional no-op: section bodies load on demand. Kept so existing
    // callers don't eagerly materialize every section payload.
    void allSections;
};

const reloadCurrentSection = async () => {
    const currentRoute = m.route.get();
    if (!currentRoute) return;
    const section = currentRoute.replace(/^\//, '');
    if (!section) return;
    // Client-only routes (the simple-capture metric browser at /source/<name>)
    // have no server-generated section payload — loadSection would fetch
    // /data/source/<name>.json and 404 on every selection change, logging an
    // error. The metric browser fetches its own catalog, so there's nothing to
    // reload here.
    if (section.startsWith('source/')) return;

    try {
        invalidateSectionLoad(section);
        delete sectionResponseCache[section];
        const data = await loadSection(section);
        if (data?.sections) preloadSections(data.sections);
        if (heatmapEnabled && !heatmapDataCache.has(currentRoute)) {
            fetchSectionHeatmapData(currentRoute, data.groups);
        }
        m.redraw();
    } catch (e) {
        console.error('Failed to reload section after selection change:', e);
    }
};

// ── Refetch-on-zoom (display-mode drill-down) ─────────────────────────────
// Server-side decimation means the browser only holds the decimated points,
// so a zoom can't reveal per-second detail on its own — we refetch the
// narrower window at the same point budget (higher resolution), down to
// native 1s once the window fits the budget. Translate a zoom into an
// absolute [start,end] seconds window, set the range override, reset the zoom
// visual (so the refetched window shows fully), and reload the section.
let _baselineRange = null;
const baselineRange = async () => {
    if (_baselineRange) return _baselineRange;
    const meta = await ViewerApi.getMetadata().catch(() => null);
    _baselineRange = queryRangeFromMeta(meta);
    return _baselineRange;
};

let _programmaticZoom = false;
let _zoomRefetchTimer = null;
// Drill-down cancellation: the AbortController for the in-flight refetch and a
// monotonic generation. A new drill-down aborts the previous and bumps the
// generation so a superseded window's late response is discarded.
let _drillController = null;
let _drillGen = 0;

// Re-run the current section's queries for the new window WITHOUT deleting the
// section cache. reloadCurrentSection() deletes the cache, which drops the
// view's data and flashes the loading page while the whole section (spec + all
// queries) re-fetches. Here the charts stay on screen and each one updates in
// place as its own query lands (progressive render), so a zoom feels live even
// when the slower histogram queries take a moment.
const refetchCurrentSectionInPlace = async ({ signal, isStale } = {}) => {
    const currentRoute = m.route.get();
    if (!currentRoute) return;
    const section = currentRoute.replace(/^\//, '');
    // A load replaced while waiting (a step change) is waited for too.
    while (section && sectionLoads.has(section)) {
        await sectionLoadSettled(section);
        if (isStale && isStale()) return;
    }
    const data = section && sectionResponseCache[section];
    // No cached section yet (shouldn't happen from a zoom) → fall back to the
    // full reload path rather than silently doing nothing.
    if (!data) { await reloadCurrentSection(); return; }
    try {
        // Refetch the line/scatter display data and — in heatmap mode — the
        // bucket heatmaps for the same window, concurrently. Both fetch paths
        // honor the range override, so each returns finer detail for the window.
        // The heatmap refetch writes the cache WITHOUT flipping heatmapLoading,
        // so the current (coarse) heatmap stays visible until the crisp window
        // data lands rather than flashing the section's LOADING state.
        const jobs = [processDashboardData(data, activeCgroupPattern, currentRoute, { isStale, signal })];
        if (heatmapEnabled && Array.isArray(data.groups)) {
            jobs.push(
                fetchHeatmapsForGroups(data.groups)
                    // Drop a superseded window's heatmaps: a newer zoom owns the cache.
                    .then((hd) => { if (!(isStale && isStale())) heatmapDataCache.set(currentRoute, hd); })
                    .catch((e) => console.error('Heatmap window refetch failed:', e)),
            );
        }
        await Promise.all(jobs);
        if (isStale && isStale()) return;
        // Synchronous redraw so the chart reconfigures run NOW, while
        // chartsState._zoomRefine is still true (applyDisplayWindow clears it
        // right after this returns). An async m.redraw() could fire after the
        // flag is reset, and the line/multi charts would rebuild (notMerge)
        // instead of sharpening in place.
        m.redraw.sync();
    } catch (e) {
        console.error('Failed to refetch section for zoom window:', e);
    }
};

// The one writer of the query-range override. It is the durable zoom state
// (the visual `zoomLevel` is transient and cleared on every refetch), so it
// is what the link carries: `from`/`to` follow it into the URL here and
// nowhere else.
const commitRangeOverride = (win) => {
    setRangeOverride(win); // { start, end } seconds, or null for full recording
    writeViewState({ from: win ? win.start : null, to: win ? win.end : null });
};

// A link's from/to clamped to the recording's extent `full` (seconds).
// Returns the window to apply, `null` when the two do not overlap (a
// warning is logged and the keys removed), or `undefined` when `full` is
// not known yet.
const clampLinkRange = (link, full) => {
    if (!full) return undefined;
    const s = Math.max(full.start, link.from);
    const e = Math.min(full.end, link.to);
    if (!(e > s)) {
        console.warn('[range] the link\'s from/to do not overlap this recording; showing the full range');
        writeViewState({ from: null, to: null });
        return null;
    }
    return { start: s, end: e };
};

// A link range that could not be clamped at bootstrap (no extent known);
// consumed by loadSection once the first section is in, when charts exist
// and no initial load is in flight to race.
let _pendingLinkClamp = null;

// Forget everything a link or a session put in the view: the range
// override and its cached extent, the GPU and cgroup selections, and the
// URL keys that carried them. Both shells call this
// when a different file is loaded, before the new file is read, so the
// previous file's window is never applied to the new one. The node and
// instance selections are re-derived from the new file's metadata by
// applyMultiNodeInfo.
const resetLinkedViewState = () => {
    _baselineRange = null;
    _pendingLinkClamp = null;
    setRangeOverride(null);
    selectedGpus = [];
    setSelectedGpus([]);
    seedSelectedCgroups([]);
    clearViewState();
};

// Re-derive the node and service-instance state from a newly loaded file's
// metadata. The site shell gets this through initDashboard; the server
// shell's upload path replaces the file without re-running initDashboard
// and used to keep the previous file's node selection, so its queries
// carried a node the new file never had.
const reapplyFileMetadata = (fm, experimentFm = null) => {
    fileMetadata = fm || null;
    applyMultiNodeInfo(experimentFm || null);
    warnSingleInstant();
};

// Say so, until dismissed, when a recording shown has every row at one
// timestamp: its charts are empty and nothing else says why. Not for a live
// agent or a followed archive, which may still gain rows. Each call replaces
// the previous call's toasts, so a toast never outlives the recording it
// names; `singleInstantGen` drops an answer that arrives after a later call.
// setTimeout's longest delay; a larger one, Infinity included, fires at once.
const UNTIL_DISMISSED = 2 ** 31 - 1;
let singleInstantToasts = [];
let singleInstantGen = 0;
const warnSingleInstant = () => {
    const gen = ++singleInstantGen;
    for (const remove of singleInstantToasts) remove();
    singleInstantToasts = [];
    if (liveMode || following) return;
    const shown = compareMode
        ? [[CAPTURE_BASELINE, baselineAlias || 'baseline'], [CAPTURE_EXPERIMENT, experimentAlias || 'experiment']]
        : [[CAPTURE_BASELINE, null]];
    for (const [id, label] of shown) {
        captureMetadata(id).then((meta) => {
            if (gen !== singleInstantGen) return;
            const message = singleInstantNotice(meta, label && `The ${label} recording`);
            if (message) singleInstantToasts.push(notify('warn', message, UNTIL_DISMISSED));
        }, () => {});
    }
};

const applyDisplayWindow = async (win) => {
    commitRangeOverride(win);
    _programmaticZoom = true;
    // Clear the zoom state silently — do NOT snap every chart back out to full
    // range before the refetch lands, or the old full-range data flashes for
    // the refetch's duration (the bouncy "intermediate state"). The refetch's
    // reconfigure resets each chart's dataZoom to the new window on its own.
    chartsState.setZoom(null, { source: null, silent: true });
    _programmaticZoom = false;

    // Cancel any drill-down still in flight: abort its requests (true network
    // cancellation on the display fetch path) and bump the generation so any
    // response that still lands is discarded rather than clobbering this window.
    if (_drillController) _drillController.abort();
    _drillController = new AbortController();
    const signal = _drillController.signal;
    const gen = ++_drillGen;
    const isStale = () => gen !== _drillGen;

    // Sharpen line/multi charts in place (merge update) rather than a notMerge
    // rebuild while the narrower window refetches — see ChartsState._zoomRefine.
    chartsState._zoomRefine = true;
    try {
        await refetchCurrentSectionInPlace({ signal, isStale });
    } finally {
        // Only clear the refine flag if we're still the current drill-down; a
        // newer one owns it otherwise.
        if (!isStale()) chartsState._zoomRefine = false;
    }
};

const onZoomRefetch = async (zoom) => {
    const full = await baselineRange();
    if (!full) return;
    const cur = getRangeOverride() || full;

    // Reset (double-click / default zoom) → back to the full recording.
    if (!zoom || chartsState.isDefaultZoom()) {
        if (getRangeOverride()) await applyDisplayWindow(null);
        return;
    }

    const span = cur.end - cur.start;
    let ns;
    let ne;
    if (zoom.startValue != null && zoom.endValue != null) {
        // Absolute axis coords (ms) from a chart drag-zoom.
        ns = zoom.startValue / 1000;
        ne = zoom.endValue / 1000;
    } else if (zoom.start != null && zoom.end != null) {
        // Percentages relative to the currently-loaded window.
        ns = cur.start + (zoom.start / 100) * span;
        ne = cur.start + (zoom.end / 100) * span;
    } else {
        return;
    }
    // Ignore degenerate / non-zoom-in selections.
    if (!(ne - ns > 1) || ne - ns >= span * 0.99) return;
    await applyDisplayWindow({ start: ns, end: ne });
};

if (typeof chartsState.subscribeZoom === 'function') {
    chartsState.subscribeZoom((zoom) => {
        // Ignore our own programmatic zoom resets, and skip when display mode
        // is off (the JSON path has native data — client-side zoom is enough).
        if (_programmaticZoom || !getDisplayMode()) return;
        clearTimeout(_zoomRefetchTimer);
        _zoomRefetchTimer = setTimeout(() => { onZoomRefetch(zoom).catch(() => {}); }, 300);
    });
}

const changeNode = async (nodeName) => {
    selectedNode = nodeName;
    setSelectedNode(nodeName);
    writeViewState({ node: nodeName });
    // Service routes don't depend on the node selector — keep their
    // caches and skip reload when one is the active route.
    clearNonServiceResponses(sectionCacheState);
    invalidateLoadsWhere((section) => !section.startsWith('service/'));
    for (const route of Array.from(heatmapDataCache.keys())) {
        if (!route.startsWith('/service/')) {
            heatmapDataCache.delete(route);
        }
    }
    const onServiceRoute = m.route.get()?.startsWith('/service/');
    if (!onServiceRoute) {
        chartsState.clear();
    }
    m.redraw();
    if (!onServiceRoute) {
        await reloadCurrentSection();
    }
};

const changeGpu = async (gpus) => {
    selectedGpus = Array.isArray(gpus) ? gpus.slice() : [];
    setSelectedGpus(selectedGpus);
    writeViewState({ gpu: selectedGpus });
    // Only the GPU section's charts depend on this; drop its cached data and
    // reload so the queries re-run with the id filter applied.
    clearNonServiceResponses(sectionCacheState);
    invalidateLoadsWhere((section) => !section.startsWith('service/'));
    for (const route of Array.from(heatmapDataCache.keys())) {
        if (baseRoute(route) === '/gpu') heatmapDataCache.delete(route);
    }
    chartsState.clear();
    m.redraw();
    await reloadCurrentSection();
};

const changeInstance = async (serviceName, instanceId) => {
    selectedInstances[serviceName] = instanceId;
    setSelectedInstance(serviceName, instanceId);
    // Scoped by the `/service/<name>` route in the hash; one key suffices.
    writeViewState({ instance: instanceId });
    const svcKey = `service/${serviceName}`;
    delete sectionResponseCache[svcKey];
    m.redraw();
    await reloadCurrentSection();
};

const CLIENT_ONLY_SECTIONS = new Set([
    'notebook',
    'selection',
    'report',
    'systeminfo',
    'metadata',
    'query_explorer',
]);

const changeGranularity = async (step) => {
    currentGranularity = step;
    setStepOverride(step);
    notebookStore.stepOverride = step ?? null;
    persistNotebook();

    const currentRoute = m.route.get();
    const section = currentRoute ? currentRoute.replace(/^\//, '') : '';

    // All cached section data is stale against the new step. Counter/gauge query
    // text no longer encodes the step (rewriteCounterQuery was removed once the
    // engine took over per-step rate), so the query-keyed tile cache would keep
    // serving the old step's decimated tiles — clear it explicitly.
    clearDisplayTiles();
    clearSectionResponses(sectionCacheState);
    invalidateLoads();
    heatmapDataCache.clear();
    // A zoom refetch waiting on the old load is superseded too.
    if (_drillController) _drillController.abort();
    _drillGen++;
    chartsState._zoomRefine = false;
    // Route zoom clear through the observable setter so any charts
    // that are still alive at this point (explorers etc.) see the
    // reset via their subscription — setZoom accepts null as "no
    // zoom" and notifies subscribers with it. Clear the query-range
    // override too, so the visual zoom and the fetched range stay in
    // sync (a partial reset desyncs charts).
    commitRangeOverride(null);
    chartsState.setZoom(null, { source: null });
    chartsState.globalZoom = null;

    // Data sections refetch themselves; client-only sections (Selection,
    // Report, System Info, Metadata, Query Explorer) need overview
    // primed so the sidebar + topnav meta stays populated after the
    // cache wipe — otherwise the whole nav collapses.
    const target = !section || CLIENT_ONLY_SECTIONS.has(section) ? 'overview' : section;

    try {
        const data = await loadSection(target);
        if (data?.sections) preloadSections(data.sections);
        m.redraw();
    } catch (_) { /* keep existing view on error */ }
};

const toggleGlobalHeatmap = async (sectionRoute, groups) => {
    heatmapEnabled = !heatmapEnabled;
    // A section still loading: fetch for the groups it ends with.
    const section = sectionRoute.replace(/^\//, '');
    if (sectionLoads.has(section)) {
        m.redraw();
        await sectionLoadSettled(section);
        groups = sectionResponseCache[section]?.groups || groups;
        if (!heatmapEnabled) return;
    }
    const cached = heatmapDataCache.get(sectionRoute);
    if (heatmapEnabled && (!cached || cached.size === 0)) {
        await fetchSectionHeatmapData(sectionRoute, groups);
    } else {
        m.redraw();
    }
};

// `isStale`, when given, returns true once this fetch is superseded; the
// heatmaps are then not cached.
let heatmapLoadingOwner = null;

const fetchSectionHeatmapData = (sectionRoute, groups, isStale = null) => {
    if (!isStale && heatmapFetches.has(sectionRoute)) return heatmapFetches.get(sectionRoute);
    // Like a section load, a heatmap fetch caches only while its generation
    // is current.
    const section = sectionRoute.replace(/^\//, '');
    const generation = generationOf(section);
    const fetch = (async () => {
        heatmapLoading = true;
        m.redraw();
        const heatmapData = await fetchHeatmapsForGroups(groups);
        if (!(isStale && isStale()) && generationOf(section) === generation) {
            heatmapDataCache.set(sectionRoute, heatmapData);
        }
        // Only the latest fetch clears the flag; an older one finishing
        // while a newer runs leaves it set.
        if (heatmapLoadingOwner === fetch) heatmapLoading = false;
        m.redraw();
    })();
    heatmapLoadingOwner = fetch;
    if (!isStale) {
        heatmapFetches.set(sectionRoute, fetch);
        fetch.finally(() => {
            if (heatmapFetches.get(sectionRoute) === fetch) heatmapFetches.delete(sectionRoute);
        }).catch(() => {});
    }
    return fetch;
};

const topNavAttrs = (data, sectionRoute, extra) => buildTopNavAttrs({
    data,
    sectionRoute,
    chartsState,
    fileChecksum,
    liveMode,
    recording,
    onStartRecording,
    onStopRecording,
    onSaveCapture,
    onUploadParquet,
    granularity: currentGranularity,
    onGranularityChange: changeGranularity,
    nodeList,
    selectedNode,
    nodeVersions,
    onNodeChange: changeNode,
    gpuList,
    selectedGpus,
    gpuSelectorActive: baseRoute(m.route.get() || '').startsWith('/gpu'),
    onGpuChange: changeGpu,
    // The window the charts are fetched for, which the time bar draws and
    // sets: a drill-down to `win` ({ start, end } seconds), or back to the
    // whole recording.
    range: getRangeOverride(),
    onRangeChange: (win) => { applyDisplayWindow(win).catch(() => {}); },
    onRangeReset: () => {
        chartsState.resetAll();
        applyDisplayWindow(null).catch(() => {});
    },
    extra: {
        // Default compare state so TopNav renders the badge in every
        // code path (Main.view, single-chart route, service route).
        // Callers may override via their own `extra`.
        compareMode,
        onDetachExperiment: compareMode ? () => { detachExperiment(); } : null,
        experimentFilename,
        baselineAlias,
        experimentAlias,
        captures: compareCaptures,
        onLoadBaseline: onUploadParquet ? (file) => onUploadParquet(file) : null,
        onLoadExperiment: onUploadParquet ? (file) => { loadExperiment(file); } : null,
        ...(extra || {}),
    },
});

// The queries of a cgroups section: `baselineQuery(query, meta)` runs a
// PromQL range query on the section's recording (over `meta`'s window, the
// current metadata's when absent), reading only its sources
// (`metadata.scope`) with the selected node applied, and `discover` resolves
// to the cgroup names, those of every capture when `compare`.
const cgroupQueries = (metadata, compare) => {
    const withNode = (query) => {
        const node = getSelectedNode();
        return node ? injectLabel(query, 'node', node) : query;
    };
    const scopedQuery = (query, meta) => executePromQLRangeQuery(
        query, meta, undefined, 'grid', metadata?.scope ?? null);
    const baselineQuery = (query, meta) => scopedQuery(withNode(query), meta);
    return {
        baselineQuery,
        discover: cgroupDiscover({ compare, baselineQuery, scopedQuery, withNode, captureQueries }),
    };
};

const SectionContent = {
    view({ attrs }) {
        // No resolved section (route doesn't match a loaded section yet,
        // e.g. mid-load or after a failed fetch): render nothing rather
        // than throwing mid-render, which desyncs mithril's DOM and
        // cascades into removeChild errors.
        if (!attrs.section) return null;
        const sectionRoute = attrs.section.route;
        const sectionName = attrs.section.name;
        const interval = attrs.interval;

        if (sectionRoute !== activeSectionRoute) {
            activeSectionRoute = sectionRoute;
            // When leaving a section with a local chart zoom, snap back
            // to the most recent global zoom. Route through setZoom so
            // the new section's charts (freshly mounted, freshly
            // subscribed) also see the snap via their subscription.
            if (chartsState.zoomSource === 'local') {
                const gz = chartsState.globalZoom || { start: 0, end: 100 };
                const isDefault = gz.start === 0 && gz.end === 100;
                chartsState.setZoom(gz, { source: isDefault ? null : 'global' });
            }
            // Re-apply the current zoom to whichever charts are
            // registered after the new section's mount + echart init
            // settles. Chart.initEchart already tries to apply on its
            // own when it runs, but its IntersectionObserver is async,
            // compare-mode experiment queries are async, and the order
            // isn't guaranteed relative to Mithril's redraw cadence —
            // deferring a replay here ensures the new charts show the
            // zoom the user had in the old section. Idempotent, so
            // wasted calls against already-synced charts are harmless.
            requestAnimationFrame(() => {
                requestAnimationFrame(() => chartsState.replayZoom());
            });
        }

        const content = contentFor(attrs.section);

        if (content === 'query') {
            return m('div#section-content', [
                m(QueryExplorer, { liveMode, isRecording: () => recording }),
            ]);
        }

        if (content === 'systeminfo') {
            return m('div#section-content', [
                m(SystemInfoView, { data: systemInfoData }),
            ]);
        }

        if (content === 'metadata') {
            return m('div#section-content', [
                m(MetadataView, { data: fileMetadata }),
            ]);
        }

        if (content === 'notebook') {
            const sectionMeta = getCachedSectionMeta(sectionResponseCache, interval);
            return m(NotebookView, {
                title: 'Notebook',
                ...sectionMeta,
                chartsState,
                fileChecksum,
                heatmapEnabled,
                heatmapLoading,
                stepOverride: currentGranularity,
                onToggleHeatmap: toggleGlobalHeatmap,
                // Compare-mode plumbing — NotebookView mirrors the
                // current viewer state, so pinning in compare mode and
                // visiting /notebook renders the compare view.
                compareMode,
                anchors: notebookStore.anchors || { baseline: 0, experiment: 0 },
                toggles: notebookStore.chartToggles || {},
                setChartToggle,
                experimentQueryRange,
                baselineAlias,
                experimentAlias,
                experimentFilename,
            });
        }

        if (content === 'selection') {
            const sectionMeta = getCachedSectionMeta(sectionResponseCache, interval);
            return m(LoadedSelectionView, {
                title: 'Selection',
                ...sectionMeta,
                chartsState,
                stepOverride: currentGranularity,
                compareMode,
                experimentQueryRange,
                baselineAlias,
                experimentAlias,
            });
        }

        if (content === 'report') {
            const sectionMeta = getCachedSectionMeta(sectionResponseCache, interval);
            return m(ReportView, {
                title: 'Report',
                ...sectionMeta,
                chartsState,
                fileChecksum,
                heatmapEnabled,
                heatmapLoading,
                stepOverride: currentGranularity,
                onToggleHeatmap: toggleGlobalHeatmap,
                compareMode,
                experimentQueryRange,
                baselineAlias,
                experimentAlias,
            });
        }

        if (sectionRoute.startsWith('/source/')) {
            const srcName = sectionRoute.slice('/source/'.length);
            // Run one plot's query through the same pipeline the dashboard
            // uses so the plot spec is populated identically (data,
            // _resolvedStyle) and Group gives it a title + working
            // heatmap/spectrum controls. processDashboardData mutates the
            // plot in place; we wrap it in a throwaway one-group payload.
            const runQuery = (plot) => processDashboardData(
                { groups: [{ name: '', subgroups: [{ name: null, plots: [plot] }] }] },
                null,
                sectionRoute,
            );
            return m('div#section-content', [
                m(MetricBrowserView(srcName), {
                    sourceName: srcName,
                    interval,
                    Group,
                    sectionRoute,
                    runQuery,
                    Chart: ChartView,
                    chartsState,
                }),
            ]);
        }

        if (sectionRoute.startsWith('/service/')) {
            const svcName = sectionRoute.replace('/service/', '');
            return renderServiceSection(attrs, Group, sectionRoute, sectionName, interval, {
                instances: serviceInstances[svcName] || [],
                selectedInstance: selectedInstances[svcName] || null,
                onInstanceChange: (id) => changeInstance(svcName, id),
            });
        }

        const { withData } = countCharts(attrs.groups);
        // A section of a recording shown beside a comparison
        // (`metadata.single_capture`) renders without the experiment.
        const sectionCompare = sectionCompares(compareMode, attrs.metadata);
        // A section of one recording of a combined archive names it.
        const titleText = attrs.section.instance
            ? `${sectionName} — ${attrs.section.instance} (${withData})`
            : `${sectionName} (${withData})`;

        if (baseRoute(attrs.section.route) === '/cgroups') {
            const { baselineQuery, discover } = cgroupQueries(attrs.metadata, sectionCompare);
            return renderCgroupSection({
                attrs,
                titleText,
                interval,
                chartsState,
                Chart: ChartView,
                CgroupSelector,
                executePromQLRangeQuery: baselineQuery,
                // The selected node filters every capture, as it does the
                // compare charts (`buildEffectiveQuery`).
                discover,
                compare: sectionCompare,
                Group,
                applyResultToPlot,
                queryMetadata: currentMetadata,
                pinTimeRange: (plot, meta) => pinTimeRange(plot, defaultRangeFor(meta)),
                substituteCgroupPattern,
                setActiveCgroupPattern: (p) => { activeCgroupPattern = p; },
                globalColorMapper,
            });
        }

        const hasSelection = chartsState.hasActiveSelection();

        const hasHistogramCharts = (attrs.groups || []).some(g =>
            collectGroupPlots(g).some(p => isHistogramPlot(p))
        );

        const unavailableCharts = attrs.metadata?.unavailable_charts || [];

        return m('div#section-content', [
            m('div.section-header-row', [
                m('h1.section-title', titleText),
                m('div.section-actions', [
                    hasSelection && m('button.section-action-btn', {
                        onclick: () => {
                            chartsState.resetAll();
                            m.redraw();
                        },
                    }, 'RESET SELECTION'),
                    // Hide the percentile↔heatmap toggle in compare
                    // mode — the compare adapter's histogram-heatmap
                    // side-by-side path doesn't yet populate experiment
                    // bucket data through fetchHeatmapsForGroups, so
                    // toggling renders the baseline heatmap next to an
                    // empty experiment pane. Re-enable when that gap
                    // is closed.
                    !sectionCompare && m('button.section-action-btn', {
                        onclick: () => toggleGlobalHeatmap(sectionRoute, attrs.groups),
                        disabled: heatmapLoading || !hasHistogramCharts,
                    }, heatmapLoading ? 'LOADING...' : (heatmapEnabled ? 'SHOW PERCENTILES' : 'SHOW HEATMAPS')),
                ]),
            ]),
            // GPU section: a two-panel selector (matching the cgroups UI) that
            // filters the non-per-GPU charts to a subset of GPU ids. Shown only
            // when the recording has more than one GPU. Per-GPU charts (queries
            // grouped `by (id)`) always show all GPUs.
            baseRoute(sectionRoute) === '/gpu' && (gpuEntries.length > 1 || gpuList.length > 1) && m(GpuSelector, {
                // The (vendor, id) pairs to choose between; `ids` is the
                // fallback for a recording whose metadata predates them.
                gpus: gpuEntries,
                ids: gpuList,
                selected: selectedGpus,
                onChange: changeGpu,
                // GPU details (name/model, memory) from System Info, matched on
                // (vendor, index), so each entry shows the device model.
                details: systemInfoData?.gpus || [],
            }),
            m('div#groups',
                attrs.groups.map((group) => m(Group, {
                    ...group, sectionRoute, sectionName, interval,
                    // A recording beside a comparison draws as one capture.
                    singleCapture: !sectionCompare,
                })),
            ),
            renderSectionNotes({
                title: 'Charts with no data',
                lead: 'The following charts have no matching data in this recording:',
                items: unavailableCharts,
                formatItem: (c) => m('li', [
                    m('strong', c.title),
                    c.subgroup ? ` — ${c.subgroup}` : '',
                    c.group ? ` (${c.group})` : '',
                ]),
            }),
        ]);
    },
};

const {
    systeminfo: systemInfoSection,
    metadata: metadataSection,
    notebook: notebookSection,
    selection: selectionSection,
    report: reportSection,
} = CLIENT_SECTIONS;

const bootstrapCacheIfNeeded = () => {
    if (Object.keys(sectionResponseCache).length > 0) return;

    loadSection('overview').then((data) => {
        if (data?.sections) preloadSections(data.sections);
        m.redraw();
    }).catch(() => {});
};

const initDashboard = (config = {}) => {
    initTheme();
    initComponents();

    systemInfoData = config.systemInfo || null;
    fileChecksum = config.fileChecksum || null;
    fileMetadata = config.fileMetadata || null;

    // Compare-mode initial state (supplied by bootstrap when /api/v1/mode
    // reported compare_mode=true).
    compareMode = config.compareMode === true;
    experimentAttached = compareMode;
    refreshCompareCaptures();
    reportMode = config.reportMode === true;
    experimentSystemInfo = config.experimentSystemInfo || null;
    experimentDurationMs = durationFromFileMetadata(config.experimentFileMetadata);
    experimentQueryRange = config.experimentQueryRange || null;
    experimentFilename = config.experimentFilename
        || (config.experimentFileMetadata
            && (config.experimentFileMetadata.filename || config.experimentFileMetadata.file_name))
        || null;
    baselineAlias = config.baselineAlias || null;
    experimentAlias = config.experimentAlias || null;

    if (config.selectionPayload && Array.isArray(config.selectionPayload.entries)) {
        loadPayloadIntoStore(reportStore, config.selectionPayload);
        reportStore.loadedFrom = 'embedded report';
    }

    // Restore step override from whichever store carries one. Report
    // (loaded from the recording) wins when both exist so a shared annotated
    // recording shows the granularity its author intended.
    const restoredStep =
        reportStore.stepOverride ?? notebookStore.stepOverride ?? null;
    if (restoredStep != null) {
        currentGranularity = restoredStep;
        setStepOverride(restoredStep);
    }

    // View state carried by the link (ui/url_state.js). A key in the URL
    // wins over localStorage for that key only. Order matters: the selectors
    // first (each is validated when its list arrives, below and in
    // loadSection), then the range, then the compare anchors once the
    // compare state is known. `time` is read by the single-chart view.
    const linkState = readViewState();
    // applyMultiNodeInfo keeps a prior selection when the node exists in
    // the union, so seeding it here is the validation.
    if (linkState.node) selectedNode = linkState.node;

    applyMultiNodeInfo(config.experimentFileMetadata);

    if (linkState.node && selectedNode !== linkState.node) {
        console.warn(`[node] "${linkState.node}" is not in this recording; using ${selectedNode}`);
        writeViewState({ node: null });
    }
    if (linkState.gpu.length > 0) {
        // Validated in loadSection when the GPU section's list arrives.
        selectedGpus = linkState.gpu.slice();
        setSelectedGpus(selectedGpus);
    }
    if (linkState.instance) {
        // Scoped by the `/service/<name>` in the hash.
        const hash = window.location.hash || '';
        const svc = hash.startsWith('#/service/')
            ? decodeURIComponent(hash.slice('#/service/'.length).split('/')[0] || '')
            : '';
        const instances = svc ? (serviceInstances[svc] || []) : [];
        if (instances.some((i) => String(i.id) === linkState.instance)) {
            selectedInstances[svc] = linkState.instance;
            setSelectedInstance(svc, linkState.instance);
        } else {
            console.warn(`[instance] "${linkState.instance}" is not an instance of ${svc || 'this route'}; ignoring`);
            writeViewState({ instance: null });
        }
    }
    seedSelectedCgroups(linkState.cgroup);

    liveMode = config.liveMode || false;
    following = config.following || false;

    // The range: set synchronously so the first section fetch is already
    // the window, clamped to the recording's extent. Both shells know the
    // extent before this runs and pass it as `config.queryRange`; when
    // they do not, the clamp waits for the first section to load (see
    // loadSection) rather than refetching under a load still in flight.
    // Live mode has no fixed extent; a relative form is not supported yet.
    if (linkState.from != null && linkState.to != null) {
        if (liveMode) {
            console.warn('[range] from/to do not apply to a live agent; ignoring');
            writeViewState({ from: null, to: null });
        } else {
            const known = config.queryRange
                && Number.isFinite(config.queryRange.start)
                && Number.isFinite(config.queryRange.end)
                ? { start: config.queryRange.start, end: config.queryRange.end }
                : null;
            if (known) _baselineRange = known;
            const clamped = clampLinkRange(linkState, known);
            if (clamped === null) {
                // Known extent, no overlap: warned inside clampLinkRange.
            } else if (clamped) {
                setRangeOverride(clamped);
                writeViewState({ from: clamped.start, to: clamped.end });
            } else {
                setRangeOverride({ start: linkState.from, end: linkState.to });
                _pendingLinkClamp = { from: linkState.from, to: linkState.to };
            }
        }
    }
    recording = config.recording !== undefined ? config.recording : false;
    onStartRecording = config.onStartRecording || null;
    onStopRecording = config.onStopRecording || null;
    onSaveCapture = config.onSaveCapture || null;
    onUploadParquet = config.onUploadParquet || null;
    onRefresh = config.onRefresh || null;

    Main = createMainComponent({
        TopNav,
        Sidebar,
        SaveModal,
        SectionContent,
        sectionResponseCache,
        getHasSystemInfo: () => systemInfoData,
        getHasFileMetadata: () => fileMetadata && Object.keys(fileMetadata).length > 0,
        getCompareBadgeAttrs: () => ({
            compareMode,
            // Baseline filename comes from TopNav's existing attrs.filename.
            experimentFilename,
            baselineAlias,
            experimentAlias,
            captures: compareCaptures,
            // The WASM viewer has no onUploadParquet handler — that path
            // is how the site viewer loads its initial recording on its own.
            // Use its absence as the "WASM mode" signal and hide both
            // per-capture Load buttons there. Server viewer always has it.
            onLoadBaseline: onUploadParquet ? (file) => onUploadParquet(file) : null,
            onLoadExperiment: onUploadParquet ? (file) => { loadExperiment(file); } : null,
        }),
        buildAttrs: topNavAttrs,
    });

    if ((liveMode || following) && onRefresh) {
        liveRefreshInterval = setInterval(onRefresh, 5000);
    }
    warnSingleInstant();

    // Compare anchors from the link, once the compare state is known: a
    // signed ms offset, or `kind:<event kind>` (resolved per capture from
    // its own events, see events/capture_events.js). Any capture id the
    // link names is applied; the registry decides which ids exist. The
    // attach-time clamp (attachExperiment) does not run on this path, so a
    // numeric experiment anchor is capped here as it would be there.
    if (compareMode) {
        pendingLinkAnchors = null;
        for (const [id, v] of Object.entries(linkState.anchors)) {
            if (id !== CAPTURE_BASELINE && id !== CAPTURE_EXPERIMENT) {
                // A named arm: applied by refreshCompareCaptures once the
                // registry says the arm exists, dropped otherwise.
                (pendingLinkAnchors ||= {})[id] = v;
                continue;
            }
            // Only the experiment is capped to its own duration, as the
            // attach-time clamp does; the baseline's duration is not known
            // here and its anchor was never clamped.
            const capped = (typeof v === 'number' && id === CAPTURE_EXPERIMENT
                && experimentDurationMs != null && v > experimentDurationMs)
                ? experimentDurationMs
                : v;
            setAnchor(id, capped);
        }
        // The family-baseline setting from the link, then whatever is in
        // effect (linked or remembered) written back so the address bar
        // describes the view a copied link will reproduce.
        if (linkState.family) setFamily(linkState.family);
        writeViewState({ anchors: notebookStore.anchors || {}, family: notebookStore.family || null });
    }

    // When the capture carries a service extension, default to that
    // service's section instead of the generic overview — the service
    // KPIs are usually what the user came to look at. In category mode
    // the canonical section is
    // the category itself (e.g. `/service/inference-library`); the
    // per-member sections from `serviceInstances` don't exist in the
    // rendered map at all.
    const categoryName = config.categoryName || null;
    const serviceNames = Object.keys(serviceInstances || {});
    // Simple-capture fallback: a foreign source has no Overview/built-in
    // sections, only `/source/<name>` entries. Land on the first one so
    // the user doesn't hit an empty `/overview` that this capture never
    // emitted. Rezolus/service files keep their existing landing.
    const defaultRoute = defaultLandingRoute({
        reportMode, categoryName, serviceNames, sections: getCachedSections(),
    });

    // A stale hash (e.g. `#/service/llm-perf` from a previous session
    // or external link to a different capture) would otherwise drive
    // mithril to a route whose data fetch throws "Unknown section" and
    // surfaces as a confusing error. Build the set of service names
    // that actually have a section in this load; if the hash points at
    // anything else, drop it so `defaultRoute` kicks in.
    const validServiceNames = new Set();
    if (categoryName) {
        validServiceNames.add(categoryName);
    } else {
        for (const name of serviceNames) validServiceNames.add(name);
        const expServiceInstances = config.experimentFileMetadata?.service_instances;
        if (expServiceInstances) {
            for (const name of Object.keys(expServiceInstances)) {
                validServiceNames.add(name);
            }
        }
    }
    {
        const hash = window.location.hash || '';
        if (hash.startsWith('#/service/')) {
            const tail = hash.slice('#/service/'.length);
            const requestedSvc = decodeURIComponent(tail.split('/')[0] || '');
            if (!validServiceNames.has(requestedSvc)) {
                window.location.hash = '';
            }
        }
    }

    m.route.prefix = '#';
    m.route(document.body, defaultRoute, {
        '/:section/chart/:chartId': {
            onmatch(params) {
                const sectionKey = params.section;
                const makeSingleChartView = () => ({
                    view() {
                        const data = sectionResponseCache[sectionKey];
                        const activeSection = getCachedSections()
                            .find(s => s.route === `/${sectionKey}`);
                        if (!data) {
                            return m('div#splash', m('div.card', [
                                m('h1', activeSection?.name || 'Loading'),
                                m('p.subtitle', 'Loading…'),
                                m('div.progress-bar',
                                    m('div.progress-fill.indeterminate'),
                                ),
                            ]));
                        }
                        return m('div', [
                            m(TopNav, topNavAttrs(data, activeSection?.route)),
                            m('main.single-chart-main', [
                                m(SingleChartView, {
                                    data,
                                    chartId: decodeURIComponent(params.chartId),
                                    applyResultToPlot,
                                    sectionRoute: `/${sectionKey}`,
                                    activeCgroupPattern: activeCgroupPattern ?? selectedCgroupSelection(`/${sectionKey}`),
                                    comparing: !!compareMode,
                                    instance: activeSection?.instance || null,
                                }),
                            ]),
                        ]);
                    },
                });

                // Resolve synchronously regardless of cache state — see
                // the matching comment in '/:section' below for rationale.
                if (!sectionResponseCache[sectionKey]) {
                    // A group in the link's selection resolves to its members
                    // only once the section's cgroups are discovered, through
                    // the queries the section's selector would run.
                    const route = `/${sectionKey}`;
                    loadSection(sectionKey, {
                        cgroupPattern: activeCgroupPattern ?? (async (section) => {
                            try {
                                await loadCgroupGroups(route, cgroupQueries(
                                    section.metadata, sectionCompares(compareMode, section.metadata),
                                ).discover);
                            } catch (e) {
                                console.warn('[cgroups] group discovery failed:', e);
                            }
                            return selectedCgroupSelection(route);
                        }),
                    })
                        .then(() => m.redraw())
                        .catch(() => {});
                }
                return makeSingleChartView();
            },
        },
        ...createServiceRoutes({
            sectionResponseCache,
            loadSection,
            preloadSections,
            chartsState,
            Main,
            TopNav,
            topNavAttrs,
            SingleChartView,
            applyResultToPlot,
            getCompareMode: () => compareMode,
            getSections: getCachedSections,
            withSharedSections: withCachedSections,
            getDefaultRoute: () => defaultRoute,
        }),
        // Foreign-source ("simple capture") sections + their expanded single
        // charts. Unlike built-in/service sections these carry no
        // server-rendered groups — the MetricBrowser fetches its own catalog
        // and runs per-metric queries client-side — so the chart route
        // reconstructs one chart from the catalog. See features/source_routes.js.
        ...createSourceRoutes({
            sectionResponseCache,
            ViewerApi,
            processDashboardData,
            applyResultToPlot,
            SingleChartView,
            TopNav,
            topNavAttrs,
            Main,
            getSections: getCachedSections,
            getCompareMode: () => compareMode,
            chartsState,
        }),
        '/about': {
            render() {
                return m('div', { style: 'display:flex;align-items:center;justify-content:center;min-height:100vh;padding:2rem' },
                    m('div.card', [
                        m('h1', 'Rezolus'),
                        m('div.version', liveMode ? 'Live Mode' : 'Viewer'),
                        m('p.subtitle', 'High-resolution systems performance telemetry agent.'),
                        m('div.link-row', [
                            m('a', { href: 'https://rezolus.com' }, 'Website'),
                            m('a', { href: 'https://github.com/iopsystems/rezolus' }, 'GitHub'),
                            m('a', { href: '#!/overview' }, 'Dashboard'),
                        ]),
                    ]),
                );
            },
        },
        '/:section': {
            onmatch(params, requestedPath) {
                // `time=raw`, `fidelity=1` and `contributors=1` are a single
                // chart's; a section is on the grid and has no Fidelity or Top
                // cgroups panel.
                writeViewState({ time: null, fidelity: null, contributors: null });
                if (m.route.get() === requestedPath) {
                    return new Promise(function () {});
                }

                if (requestedPath !== m.route.get()) {
                    chartsState.charts.clear();
                    if (params.section !== 'cgroups') {
                        activeCgroupPattern = null;
                    }
                    window.scrollTo(0, 0);
                }

                updateDocumentTitle(params.section);

                if (params.section === 'systeminfo') {
                    bootstrapCacheIfNeeded();
                    return buildClientOnlySectionView(
                        Main,
                        sectionResponseCache,
                        getCachedSections,
                        systemInfoSection,
                        () => compareMode,
                    );
                }

                if (params.section === 'metadata') {
                    bootstrapCacheIfNeeded();
                    return buildClientOnlySectionView(
                        Main,
                        sectionResponseCache,
                        getCachedSections,
                        metadataSection,
                        () => compareMode,
                    );
                }

                if (params.section === 'notebook') {
                    bootstrapCacheIfNeeded();
                    return buildClientOnlySectionView(
                        Main,
                        sectionResponseCache,
                        getCachedSections,
                        notebookSection,
                        () => compareMode,
                    );
                }

                if (params.section === 'selection') {
                    bootstrapCacheIfNeeded();
                    return buildClientOnlySectionView(
                        Main,
                        sectionResponseCache,
                        getCachedSections,
                        selectionSection,
                        () => compareMode,
                    );
                }

                if (params.section === 'report') {
                    bootstrapCacheIfNeeded();
                    return buildClientOnlySectionView(
                        Main,
                        sectionResponseCache,
                        getCachedSections,
                        reportSection,
                        () => compareMode,
                    );
                }

                const cachedView = (sectionKey, path) => ({
                    view() {
                        const data = sectionResponseCache[sectionKey];
                        const activeSection = getCachedSections().find(
                            (section) => section.route === path,
                        );
                        if (!data) {
                            // Cache miss: the synchronous route resolution
                            // above already unmounted the previous section's
                            // chart canvases. Show a splash/progress bar
                            // styled the same as the initial-load splash so
                            // the user gets clear in-flight feedback until
                            // loadSection settles and triggers a redraw.
                            return m('div#splash', m('div.card', [
                                m('h1', activeSection?.name || 'Loading'),
                                m('p.subtitle', 'Loading…'),
                                m('div.progress-bar',
                                    m('div.progress-fill.indeterminate'),
                                ),
                            ]));
                        }
                        return m(Main, {
                            ...withCachedSections(data),
                            activeSection,
                            compareMode,
                        });
                    },
                });

                // Resolve the route synchronously even on a cache miss so
                // the old section's DOM unmounts immediately (firing each
                // ChartView's onremove → Chart.destroy() →
                // echart.dispose()). cachedView falls back to a
                // "Loading…" placeholder while data is in flight,
                // which gets replaced by the populated view via m.redraw()
                // once loadSection settles.
                if (!sectionResponseCache[params.section]) {
                    loadSection(params.section, { early: true })
                        .then((data) => {
                            if (data?.sections) preloadSections(data.sections);
                            if (heatmapEnabled && !heatmapDataCache.has(requestedPath)) {
                                fetchSectionHeatmapData(requestedPath, data.groups);
                            }
                            m.redraw();
                        })
                        .catch((err) => {
                            // Stale URL pointing at a missing section. Drop
                            // back to the dashboard's default route instead
                            // of letting the "Unknown section" error bubble.
                            // If defaultRoute itself points at the failing
                            // section (can happen when serviceInstances and
                            // dashboard_sections disagree on naming), fall
                            // through to /overview to avoid bouncing into
                            // the same broken route.
                            console.warn(`[viewer] section ${params.section} not available; redirecting`, err);
                            const failingRoute = `/${params.section}`;
                            const target = defaultRoute === failingRoute ? '/overview' : defaultRoute;
                            if (target && target !== m.route.get()) {
                                m.route.set(target);
                            }
                        });
                } else if (heatmapEnabled && !heatmapDataCache.has(requestedPath)
                    && !sectionLoads.has(params.section)) {
                    fetchSectionHeatmapData(requestedPath, sectionResponseCache[params.section].groups);
                }
                return cachedView(params.section, requestedPath);
            },
        },
    });

    // Initial title refresh — m.route's onmatch may resolve before
    // fileMetadata is set on first load, and same-path reload (Load
    // Parquet) suppresses onmatch entirely. Force-refresh once
    // fileMetadata is in hand.
    const currentRoute = (m.route.get() || '').split('/')[1] || '';
    updateDocumentTitle(currentRoute);
};

// Double-click anywhere resets zoom and clears all pin selections, except on
// the time bar, where a double-click on a time label edits it.
document.addEventListener('dblclick', (e) => {
    if (e.target.closest?.('.time-range-bar')) return;
    if (!chartsState.isDefaultZoom() || chartsState.charts.size > 0) {
        chartsState.resetAll();
        m.redraw();
    }
});

const getHeatmapEnabled = () => heatmapEnabled;
const getActiveCgroupPattern = () => activeCgroupPattern;
const getRecording = () => recording;
const setRecording = (value) => { recording = value; };

// Stop the periodic refresh: the follow of an archive file ended (it was
// finalized or removed, or the baseline was replaced).
const stopRefreshing = () => {
    if (liveRefreshInterval) clearInterval(liveRefreshInterval);
    liveRefreshInterval = null;
};

// Called on each refresh with the baseline's metadata: a live recording or a
// followed archive grew, or a followed hindsight buffer evicted its oldest
// rows. The drill-down's full range is updated, and a committed window that
// starts before the new start is cut to it, or dropped when none of it is
// left. In compare mode the experiment's range is read again, and replaced
// when it changed, which makes each compare chart fetch the experiment again
// (CompareChartWrapper compares the range it fetched with the current one).
const noteRecordingExtent = async (meta) => {
    const range = queryRangeFromMeta(meta);
    if (range) {
        _baselineRange = range;
        const override = getRangeOverride();
        const clamped = clampRangeToExtent(override, range);
        if (clamped !== override) {
            if (clamped === null) {
                console.info('[range] the selected window is no longer in the recording; showing the full range');
            }
            commitRangeOverride(clamped);
        }
    }
    if (compareMode) {
        clearCaptureMemo();
        const expMeta = await captureMetadata(CAPTURE_EXPERIMENT).catch(() => null);
        const expRange = queryRangeFromMeta(expMeta);
        if (expRange && !sameExtent(expRange, experimentQueryRange)) {
            experimentQueryRange = expRange;
        }
    }
};

export { initDashboard, SectionContent, sectionResponseCache, cacheSectionResponse, bootstrapSharedSections, clearViewerCaches, resetLinkedViewState, reapplyFileMetadata, chartsState, loadSection, preloadSections, getHeatmapEnabled, heatmapDataCache, fetchSectionHeatmapData, getActiveCgroupPattern, getRecording, setRecording, stopRefreshing, noteRecordingExtent, attachExperiment, detachExperiment, durationFromFileMetadata, setChartToggle };
