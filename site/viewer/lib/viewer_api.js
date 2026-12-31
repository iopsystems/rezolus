// WASM API adapter for site/viewer frontend.
// Mirrors the server viewer's transport layer; queries run via WASM.

let registry = null;

const ensureRegistry = () => {
    if (!registry) throw new Error('No recording loaded');
};

const ensureAttached = (captureId) => {
    ensureRegistry();
    if (!registry.has(captureId)) {
        throw new Error(`capture '${captureId}' not attached`);
    }
};

// A template carried in a recording's metadata that did not parse falls back
// to the built-in one; the server viewer logs that to its terminal, and the
// browser logs it to the console. `init_templates` returns the capture's
// notices on every call, and a capture's templates are initialised more than
// once in a session (attach, compare, re-attach), so each distinct notice is
// logged once.
const loggedTemplateNotices = new Set();
const logTemplateNotices = (noticesJson) => {
    try {
        for (const notice of JSON.parse(noticesJson || '[]')) {
            if (loggedTemplateNotices.has(notice)) continue;
            loggedTemplateNotices.add(notice);
            console.warn(notice);
        }
    } catch (_) {
        // Notices are advisory; a malformed list is not worth failing a load.
    }
};

// A built-in section the dashboard template could not expand arrives as an
// empty view whose `metadata.template_error` says why; each distinct message
// is logged once. Mirrored in the server copy.
const loggedSectionErrors = new Set();
const logSectionTemplateError = (view) => {
    const message = view && view.metadata && view.metadata.template_error;
    if (typeof message !== 'string' || loggedSectionErrors.has(message)) return;
    loggedSectionErrors.add(message);
    console.warn(message);
};

// A query's scope as the backend reads it: the uuids of the sources it
// reads, separated by commas (`display_wire::parse_scope`), or null to read
// every source. `scope` is an array of uuids, a string of them, or
// null/undefined. An empty array is refused rather than read as every
// source, which would read every recording of a combined archive.
const scopeArg = (scope) => {
    if (scope === null || scope === undefined) return null;
    if (typeof scope === 'string') return scope;
    if (Array.isArray(scope) && scope.length > 0) return scope.join(',');
    throw new TypeError(`a query scope is a non-empty array of uuids: ${JSON.stringify(scope)}`);
};

const ViewerApi = {
    setRegistry(instance) {
        registry = instance;
    },

    registry() {
        return registry;
    },

    // `fileName` is the baseline's file name when `filename` is a label
    // the page shows instead (an alias).
    async attachBaseline(data, filename, fileName = filename) {
        ensureRegistry();
        registry.attach('baseline', data, filename);
        registry.set_baseline_name(fileName);
    },

    // The refusal of `file` before it is read into memory, when it is a
    // format the browser converts and is larger than it converts (the WASM
    // module's `upload_refusal`, from the file's first 4 KiB); null when
    // the file may be read.
    async uploadRefusal(file) {
        const wasmModule = await import('../pkg/wasm_viewer.js');
        await wasmModule.default();
        const head = new Uint8Array(await file.slice(0, 4096).arrayBuffer());
        return wasmModule.upload_refusal(head, file.size, file.name || 'upload') ?? null;
    },

    async attachExperiment(file) {
        ensureRegistry();
        const refusal = await this.uploadRefusal(file);
        if (refusal) throw new Error(refusal);
        const data = new Uint8Array(await file.arrayBuffer());
        registry.attach('experiment', data, file.name || 'experiment.dendro');
    },

    // Attach an experiment capture from raw bytes (no File wrapper). Used
    // by the demo URL flow to feed pre-fetched recording buffers into the
    // WASM registry.
    async attachExperimentBytes(bytes, filename) {
        ensureRegistry();
        registry.attach('experiment', bytes, filename || 'experiment.dendro');
    },

    // Whether a capture slot currently holds anything. The registry fills
    // BOTH slots on its own when an attached `.rez` holds two recordings, so
    // the caller cannot know from what it passed in.
    hasCapture(captureId) {
        return !!registry && registry.has(captureId);
    },

    // Anything the last attach wants said out loud — currently only "this
    // archive holds more recordings than are being shown". Returns an array of
    // strings, empty when there is nothing to report.
    attachNotices() {
        if (!registry || typeof registry.notices !== 'function') return [];
        try {
            const parsed = JSON.parse(registry.notices());
            return Array.isArray(parsed) ? parsed : [];
        } catch (_) {
            return [];
        }
    },

    async detachExperiment() {
        ensureRegistry();
        registry.detach('experiment');
    },

    // The attached captures, anchor first: `[{ id, alias }, ...]`. Mirrors the
    // server copy's `/api/v1/captures`; the WASM registry answers directly.
    async getCaptures() {
        if (!registry || typeof registry.captures !== 'function') return [];
        try {
            const parsed = JSON.parse(registry.captures());
            return Array.isArray(parsed) ? parsed : [];
        } catch (_) {
            return [];
        }
    },

    async getMetadata(captureId = 'baseline') {
        ensureAttached(captureId);
        const response = JSON.parse(registry.metadata(captureId));
        if (response.status !== 'success') {
            throw new Error('Failed to get metadata');
        }
        return response;
    },

    async getSystemInfo(captureId = 'baseline') {
        ensureAttached(captureId);
        const sysinfo = registry.systeminfo(captureId);
        return sysinfo ? JSON.parse(sysinfo) : null;
    },

    async getSelection(captureId = 'baseline') {
        ensureAttached(captureId);
        const selection = registry.selection(captureId);
        return selection ? JSON.parse(selection) : null;
    },

    async getFileMetadata(captureId = 'baseline') {
        ensureAttached(captureId);
        const json = registry.file_metadata_json(captureId);
        return json ? JSON.parse(json) : {};
    },

    async getSection(section, background = false, captureId = 'baseline') {
        ensureAttached(captureId);
        const json = registry.get_section(captureId, section);
        if (!json) throw new Error(`Unknown section: ${section}`);
        const view = JSON.parse(json);
        logSectionTemplateError(view);
        return view;
    },

    async getSections(captureId = 'baseline') {
        ensureAttached(captureId);
        const json = registry.get_sections(captureId);
        return json ? JSON.parse(json) : [];
    },

    // `signal` is accepted (unused — in-process) to keep positional parity with
    // the server adapter so data.js can call both the same way.
    async queryRange(query, start, end, step, captureId = 'baseline', signal = undefined, rateMode = 'grid', scope = null) {
        ensureAttached(captureId);
        return JSON.parse(registry.query_range(captureId, query, start, end, step, rateMode || 'grid', scopeArg(scope)));
    },

    // Display-mode range query. The WASM backend returns the SAME compact binary
    // body as the server (both via dashboard::display_wire), so the shared
    // frontend decodes it identically. In-process, so there's no network to
    // abort — `signal`/`captureId` opts match the server adapter's shape but the
    // registry call is synchronous. A non-series result throws, so the caller
    // falls back to the JSON query path exactly like the server adapter.
    async queryRangeDisplay(query, start, end, step, { points = 500, band = null, captureId = 'baseline', rateMode = 'grid', scope = null } = {}) {
        ensureAttached(captureId);
        const bytes = registry.query_range_display(captureId, query, start, end, step, points, band || '', rateMode || 'grid', scopeArg(scope));
        // wasm-bindgen hands back a fresh Uint8Array; hand up a plain ArrayBuffer
        // so decodeDisplayBinary / decodeHeatmapBinary can view it zero-copy.
        return { buffer: bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) };
    },

    // The sampling fidelity of a chart's query (dashboard::fidelity), from
    // the same parameters as its range query; `points` is the display
    // budget, null for a plain range query. Same JSON as the server's
    // /api/v1/fidelity, with `drawnStart`/`drawnEnd` as there.
    async getFidelity(query, start, end, step, { points = null, captureId = 'baseline', rateMode = 'grid', scope = null, drawnStart = null, drawnEnd = null } = {}) {
        ensureAttached(captureId);
        return JSON.parse(registry.fidelity(
            captureId, query, start, end, step, points || 0, rateMode || 'grid', scopeArg(scope),
            drawnStart ?? undefined, drawnEnd ?? undefined,
        ));
    },

    async getInfo(captureId = 'baseline') {
        ensureAttached(captureId);
        return JSON.parse(registry.info(captureId));
    },

    async getMetrics(source = null, captureId = 'baseline') {
        ensureAttached(captureId);
        return JSON.parse(registry.metrics(captureId, source));
    },

    async getTimestamps(source = null, captureId = 'baseline') {
        ensureAttached(captureId);
        return JSON.parse(registry.timestamps(captureId, source));
    },

    initTemplates(templatesJson, captureId = 'baseline') {
        ensureAttached(captureId);
        logTemplateNotices(registry.init_templates(captureId, templatesJson));
    },

    regenerateCombined(templatesJson, categoryName) {
        ensureRegistry();
        registry.regenerate_combined(
            templatesJson,
            categoryName ?? undefined,
        );
    },

    // Mirror of the server's POST /api/v1/save_with_selection. The
    // WASM registry builds a .dendro report of the loaded recordings
    // locally. The Blob's MIME is best-effort; the file extension is what
    // the browser download is named by.
    async saveWithSelection(payload) {
        ensureAttached('baseline');
        const bytes = registry.save_with_selection(JSON.stringify(payload));
        // `.dendro`: the one container a report is.
        const extension = registry.report_extension();
        return { bytes, mime: 'application/octet-stream', extension };
    },
};

export { ViewerApi };
