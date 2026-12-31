// Backend API adapter for src/viewer frontend.
// Transport abstraction mirrors the site/viewer WASM adapter — keep the
// two in sync.

const MAX_UPLOAD_BYTES = 50 * 1024 * 1024; // 50 MB — must match server DefaultBodyLimit

const formatMB = (bytes) => (bytes / (1024 * 1024)).toFixed(1);

const backendRequest = (opts) => {
    // `signal` (an AbortSignal) lets callers cancel an in-flight request — used
    // by the zoom drill-down and the live refresh to abort superseded queries.
    // m.request has no native abort, so hook the XHR via its `config`
    // callback. m.request's promise never settles once its XHR is aborted, so
    // the returned promise rejects with an AbortError on abort instead.
    const { signal, ...rest } = opts;
    const req = { withCredentials: true, ...rest };
    if (!signal) return m.request(req);
    req.config = (xhr) => {
        if (signal.aborted) xhr.abort();
        else signal.addEventListener('abort', () => xhr.abort(), { once: true });
        return xhr;
    };
    return new Promise((resolve, reject) => {
        const onAbort = () => reject(new DOMException('Aborted', 'AbortError'));
        if (signal.aborted) { onAbort(); return; }
        signal.addEventListener('abort', onAbort, { once: true });
        m.request(req).then(resolve, reject);
    });
};

const sectionUrl = (section) => `/data/${section}.json`;

// A built-in section the dashboard template could not expand arrives as an
// empty view whose `metadata.template_error` says why. The server logs it to
// its terminal; the page logs each distinct message to the console once.
// Mirrored in the WASM copy.
const loggedSectionErrors = new Set();
const logSectionTemplateError = (view) => {
    const message = view && view.metadata && view.metadata.template_error;
    if (typeof message !== 'string' || loggedSectionErrors.has(message)) return;
    loggedSectionErrors.add(message);
    console.warn(message);
};

// Return '?capture=<id>' for non-baseline captures, '' otherwise. The
// backend treats the absence of the param as "baseline".
const captureQS = (captureId) =>
    (captureId && captureId !== 'baseline') ? `?capture=${captureId}` : '';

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
    async getMode() {
        return backendRequest({ method: 'GET', url: '/api/v1/mode' });
    },

    // The attached captures, anchor first: `[{ id, alias }, ...]`. The N-way
    // overlay enumerates this to know what to draw. Mirrored in the WASM copy.
    async getCaptures() {
        return backendRequest({ method: 'GET', url: '/api/v1/captures' });
    },

    async getMetadata(captureId = 'baseline') {
        return backendRequest({ method: 'GET', url: `/api/v1/metadata${captureQS(captureId)}` });
    },

    async getSystemInfo(captureId = 'baseline') {
        return backendRequest({ method: 'GET', url: `/api/v1/systeminfo${captureQS(captureId)}` });
    },

    async getSelection() {
        return backendRequest({ method: 'GET', url: '/api/v1/selection' });
    },

    async getFileMetadata(captureId = 'baseline') {
        return backendRequest({ method: 'GET', url: `/api/v1/file_metadata${captureQS(captureId)}` });
    },

    async reset() {
        return backendRequest({ method: 'POST', url: '/api/v1/reset', background: true });
    },

    async uploadParquet(file) {
        if (file.size > MAX_UPLOAD_BYTES) {
            throw new Error(
                `File is too large (${formatMB(file.size)} MB). Maximum upload size is ${formatMB(MAX_UPLOAD_BYTES)} MB.`,
            );
        }
        const data = await file.arrayBuffer();
        try {
            return await backendRequest({
                method: 'POST',
                url: '/api/v1/upload',
                body: data,
                serialize: (v) => v,
                headers: {
                    'Content-Type': 'application/octet-stream',
                    'x-rezolus-filename': file.name || 'upload.dendro',
                },
            });
        } catch (e) {
            if (e.code === 413) {
                throw new Error(
                    `File is too large (${formatMB(file.size)} MB). Maximum upload size is ${formatMB(MAX_UPLOAD_BYTES)} MB.`,
                );
            }
            throw e;
        }
    },

    async connectAgent(url) {
        return backendRequest({
            method: 'POST',
            url: '/api/v1/connect',
            body: url,
            serialize: (v) => v,
            headers: {
                'Content-Type': 'text/plain',
            },
        });
    },

    /// Ask the local server to fetch + ingest a remote parquet in one
    /// hop. The bytes never traverse the browser. The server validates
    /// the URL against its --proxy-allow list and 403s if disallowed.
    async loadFromUrl(url, filename = null) {
        return backendRequest({
            method: 'POST',
            url: '/api/v1/load_url',
            body: { url, filename },
            headers: {
                'Content-Type': 'application/json',
            },
        });
    },

    saveUrl() {
        return '/api/v1/save';
    },

    async getSections(captureId = 'baseline') {
        return backendRequest({
            method: 'GET',
            url: `/api/v1/sections${captureQS(captureId)}`,
        });
    },

    async getSection(section, background = false) {
        const view = await backendRequest({
            method: 'GET',
            url: sectionUrl(section),
            background,
        });
        logSectionTemplateError(view);
        return view;
    },

    async queryRange(query, start, end, step, captureId = 'baseline', signal = undefined, rateMode = 'grid', scope = null) {
        const params = new URLSearchParams({
            query,
            start: String(start),
            end: String(end),
            step: String(step),
        });
        if (captureId && captureId !== 'baseline') {
            params.set('capture', captureId);
        }
        if (rateMode && rateMode !== 'grid') params.set('rate_mode', rateMode);
        const scopeParam = scopeArg(scope);
        if (scopeParam !== null) params.set('scope', scopeParam);
        return backendRequest({
            method: 'GET',
            url: `/api/v1/query_range?${params.toString()}`,
            background: true,
            signal,
        });
    },

    // Display-mode range query: returns the decimated boxplot binary body
    // (see dashboard::display_wire::encode_display_binary) as an
    // ArrayBuffer, or, when the engine returns an error or a non-Series
    // result, the parsed JSON under `{ json }`. Uses raw fetch since
    // m.request is JSON-oriented.
    async queryRangeDisplay(query, start, end, step, { points = 500, band = null, captureId = 'baseline', signal = undefined, rateMode = 'grid', scope = null } = {}) {
        const params = new URLSearchParams({
            query,
            start: String(start),
            end: String(end),
            step: String(step),
            format: 'display',
            points: String(points),
        });
        if (band) params.set('band', band);
        if (captureId && captureId !== 'baseline') params.set('capture', captureId);
        if (rateMode && rateMode !== 'grid') params.set('rate_mode', rateMode);
        const scopeParam = scopeArg(scope);
        if (scopeParam !== null) params.set('scope', scopeParam);
        const resp = await fetch(`/api/v1/query_range?${params.toString()}`, {
            credentials: 'include',
            cache: 'no-store',
            signal,
        });
        if (!resp.ok) throw new Error(`query_range HTTP ${resp.status}`);
        const ct = resp.headers.get('content-type') || '';
        if (!ct.includes('octet-stream')) {
            return { json: await resp.json() };
        }
        return { buffer: await resp.arrayBuffer() };
    },

    // The sampling fidelity of a chart's query (dashboard::fidelity), from
    // the same parameters as its range query; `points` is the display
    // budget, null for a plain range query. The WASM adapter answers the
    // same from Viewer::fidelity. `start`/`end` are the part of the chart
    // in view; `drawnStart`/`drawnEnd` the range its data was fetched over,
    // when that differs.
    async getFidelity(query, start, end, step, { points = null, captureId = 'baseline', signal = undefined, rateMode = 'grid', scope = null, drawnStart = null, drawnEnd = null } = {}) {
        const params = new URLSearchParams({
            query,
            start: String(start),
            end: String(end),
            step: String(step),
        });
        if (points) params.set('points', String(points));
        if (drawnStart != null) params.set('drawn_start', String(drawnStart));
        if (drawnEnd != null) params.set('drawn_end', String(drawnEnd));
        if (captureId && captureId !== 'baseline') params.set('capture', captureId);
        if (rateMode && rateMode !== 'grid') params.set('rate_mode', rateMode);
        const scopeParam = scopeArg(scope);
        if (scopeParam !== null) params.set('scope', scopeParam);
        return backendRequest({
            method: 'GET',
            url: `/api/v1/fidelity?${params.toString()}`,
            background: true,
            signal,
        });
    },

    async getMetrics(source = null, captureId = 'baseline') {
        const params = new URLSearchParams();
        if (source) params.set('source', source);
        if (captureId && captureId !== 'baseline') {
            params.set('capture', captureId);
        }
        const qs = params.toString();
        return backendRequest({
            method: 'GET',
            url: `/api/v1/metrics${qs ? `?${qs}` : ''}`,
        });
    },

    async getTimestamps(source = null, captureId = 'baseline') {
        const params = new URLSearchParams();
        if (source) params.set('source', source);
        if (captureId && captureId !== 'baseline') {
            params.set('capture', captureId);
        }
        const qs = params.toString();
        return backendRequest({
            method: 'GET',
            url: `/api/v1/timestamps${qs ? `?${qs}` : ''}`,
        });
    },

    async attachExperiment(file) {
        if (file.size > MAX_UPLOAD_BYTES) {
            throw new Error(
                `File is too large (${formatMB(file.size)} MB). Maximum upload size is ${formatMB(MAX_UPLOAD_BYTES)} MB.`,
            );
        }
        const data = await file.arrayBuffer();
        try {
            return await backendRequest({
                method: 'POST',
                url: '/api/v1/captures/experiment',
                body: data,
                serialize: (v) => v,
                headers: {
                    'Content-Type': 'application/octet-stream',
                    'x-rezolus-filename': file.name || 'experiment.dendro',
                },
            });
        } catch (e) {
            if (e.code === 413) {
                throw new Error(
                    `File is too large (${formatMB(file.size)} MB). Maximum upload size is ${formatMB(MAX_UPLOAD_BYTES)} MB.`,
                );
            }
            throw e;
        }
    },

    async detachExperiment() {
        return backendRequest({ method: 'DELETE', url: '/api/v1/captures/experiment' });
    },

    // POST the selection payload and stream the resulting .dendro report
    // back as bytes. Mirrors the
    // WASM adapter's `saveWithSelection` shape so callers can stay
    // transport-agnostic. Server's Content-Type / Content-Disposition
    // tell us which extension to use on the download.
    async saveWithSelection(payload) {
        const resp = await fetch('/api/v1/save_with_selection', {
            method: 'POST',
            credentials: 'include',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
        });
        if (!resp.ok) {
            const detail = await resp.text().catch(() => '');
            throw new Error(`save failed (HTTP ${resp.status})${detail ? `: ${detail}` : ''}`);
        }
        const mime = resp.headers.get('content-type') || 'application/octet-stream';
        // The server names the download (rezolus-report.dendro: a report is
        // a .dendro whatever the source); trust its extension rather than
        // guessing from the MIME, which is octet-stream.
        const disposition = resp.headers.get('content-disposition') || '';
        const named = /filename="?([^"]+)"?/.exec(disposition)?.[1] || '';
        const extension = ['.dendro', '.rez'].find((e) => named.endsWith(e)) || '.dendro';
        const bytes = new Uint8Array(await resp.arrayBuffer());
        return { bytes, mime, extension };
    },

};

export { ViewerApi };
