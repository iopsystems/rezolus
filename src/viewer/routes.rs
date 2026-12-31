//! HTTP routing and read-side handlers.
//!
//! Action handlers (upload, attach, save, connect, ingest, …) live in
//! `super::actions` and are wired in here.

use std::sync::Arc;

use axum::extract::{Path as AxumPath, Query, State};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use axum::Router;
use http::{header, StatusCode};
use tower::ServiceBuilder;
use tower_http::compression::CompressionLayer;
use tower_http::decompression::RequestDecompressionLayer;
use tower_livereload::LiveReloadLayer;
use tracing::warn;

#[cfg(not(feature = "developer-mode"))]
use http::{HeaderMap, Uri};
#[cfg(not(feature = "developer-mode"))]
use include_dir::{include_dir, Dir};

#[cfg(feature = "developer-mode")]
use std::path::Path;
#[cfg(feature = "developer-mode")]
use tower_http::services::{ServeDir, ServeFile};

use std::sync::atomic::Ordering;

use dashboard::display_wire;
use metriken_query::QueryError;

use super::actions;
use super::capture_registry::{self};
use super::state::{self, ApiResponse, AppState, CaptureParam};

#[cfg(not(feature = "developer-mode"))]
static ASSETS: Dir<'_> = include_dir!("src/viewer/assets");

/// The viewer's assets in the source tree, which developer mode serves and
/// watches in place of the embedded copy.
#[cfg(feature = "developer-mode")]
pub(super) const DEV_ASSETS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/viewer/assets");

pub fn app(livereload: LiveReloadLayer, app_state: AppState) -> Router {
    let app_state = Arc::new(app_state);

    // API routes get Cache-Control: no-store to prevent browsers from
    // returning stale data during live mode polling.
    let api_routes = Router::new()
        .route("/query", get(instant_query))
        .route("/query_range", get(range_query))
        .route("/fidelity", get(fidelity_handler))
        .route("/labels", get(label_names))
        .route("/label/{name}/values", get(label_values))
        .route("/metadata", get(metadata))
        .route("/mode", get(mode))
        .route("/reset", axum::routing::post(actions::reset_tsdb))
        .route("/save", get(actions::save_capture))
        .route("/systeminfo", get(systeminfo_handler))
        .route("/selection", get(selection_handler))
        .route("/sections", get(sections_handler))
        .route("/file_metadata", get(file_metadata_handler))
        .route("/captures", get(captures_handler))
        .route("/metrics", get(metrics_handler))
        .route("/timestamps", get(timestamps_handler))
        .route(
            "/upload",
            axum::routing::post(actions::upload_parquet)
                .layer(axum::extract::DefaultBodyLimit::max(50 * 1024 * 1024)),
        )
        .route(
            "/captures/experiment",
            axum::routing::post(actions::attach_experiment)
                .delete(actions::detach_experiment)
                .layer(axum::extract::DefaultBodyLimit::max(50 * 1024 * 1024)),
        )
        .route("/connect", axum::routing::post(actions::connect_agent))
        .route(
            "/save_with_selection",
            axum::routing::post(actions::save_with_selection),
        )
        .route("/load_url", axum::routing::post(actions::load_url))
        .layer(axum::middleware::map_response(
            |mut response: Response| async move {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("no-store"),
                );
                response
            },
        ));

    let router = Router::new()
        .route("/about", get(about))
        .route("/data/{*path}", get(data))
        .nest("/api/v1", api_routes)
        .with_state(app_state.clone());

    #[cfg(feature = "developer-mode")]
    let router = {
        warn!("running in developer mode: serving assets from {DEV_ASSETS_DIR}");
        let assets = Path::new(DEV_ASSETS_DIR);
        router
            .route_service("/", ServeFile::new(assets.join("index.html")))
            .nest_service(
                "/lib/charts",
                ServeDir::new(Path::new(metriken_charts::ASSETS_PATH).join("charts")),
            )
            .route_service(
                "/lib/charts.css",
                ServeFile::new(Path::new(metriken_charts::ASSETS_PATH).join("charts.css")),
            )
            .nest_service("/lib", ServeDir::new(assets.join("lib")))
            .fallback_service(ServeFile::new(assets.join("index.html")))
    };

    #[cfg(not(feature = "developer-mode"))]
    let router = {
        router
            .route_service("/", get(index))
            .nest_service("/lib", get(lib))
            .fallback_service(get(index))
    };

    router.layer(
        ServiceBuilder::new()
            .layer(RequestDecompressionLayer::new())
            .layer(CompressionLayer::new())
            .layer(livereload),
    )
}

/// Shared HTML head for standalone pages. Reuses the main viewer
/// stylesheet and applies the saved theme before first paint.
const STANDALONE_HEAD: &str = r#"<meta charset="utf-8"/>
<meta name="viewport" content="width=device-width, initial-scale=1"/>
<script>!function(){var t=localStorage.getItem('rezolus-theme');if(t==='light'||t==='dark')document.documentElement.setAttribute('data-theme',t)}()</script>
<link rel="stylesheet" href="/lib/style.css"/>
<style>body{display:flex;align-items:center;justify-content:center;padding:2rem}</style>"#;

async fn about() -> axum::response::Html<String> {
    let version = env!("CARGO_PKG_VERSION");
    axum::response::Html(format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head><title>Rezolus — About</title>
{STANDALONE_HEAD}
</head>
<body>
<div class="card">
  <h1>Rezolus</h1>
  <div class="version">v{version}</div>
  <p class="subtitle">High-resolution systems performance telemetry agent.</p>
  <div class="link-row">
    <a href="https://rezolus.com">Website</a>
    <a href="https://github.com/iopsystems/rezolus">GitHub</a>
    <a href="/">Dashboard</a>
  </div>
</div>
</body>
</html>"#
    ))
}

/// Per-section dashboard JSON, generated lazily and memoized.
async fn data(State(state): State<Arc<AppState>>, AxumPath(path): AxumPath<String>) -> Response {
    // Path arrives as "cpu.json" or "service/vllm.json"; LazySectionStore
    // expects "/cpu", "/service/vllm".
    let stem = path.strip_suffix(".json").unwrap_or(&path);
    let route = format!("/{stem}");

    // A section not yet generated reads the recording to find its series,
    // so it is generated in a query slot, under the read lock: `mode` and
    // `sections` are answered meanwhile. Two requests for the same new
    // section can both generate it; the second insert replaces the first.
    // A store replaced meanwhile (a reset or an attach) does not take it.
    let cached = state.sections.read().cached(&route).cloned();
    let value = match cached {
        Some(value) => Some(value),
        None => {
            on_query_slot(&state, move |state| {
                let data = state.baseline_data();
                let (id, value) = {
                    let store = state.sections.read();
                    (store.id(), store.generate(&route, data.as_ref())?)
                };
                state.sections.write().insert(id, &route, value.clone());
                Some(value)
            })
            .await
        }
    };

    let Some(mut value) = value else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // Overlay findings on the response clone, never in the section cache.
    if let Some(experiment) = state.captures.get(capture_registry::CaptureId::Experiment) {
        dashboard::errata::add_experiment_errata(
            &mut value,
            &dashboard::errata::for_source(experiment.as_ref()),
        );
    }
    // The lazy generator already produces lean bodies, but keep the
    // strip as cheap insurance against accidental re-introduction.
    strip_sections_from_section_payload(&mut value);
    match serde_json::to_string(&value) {
        Ok(body) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            body,
        )
            .into_response(),
        Err(e) => {
            warn!("section response serialization failed for {path}: {e}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Drop the navigation `sections` array from a section payload before
/// returning it. Each cached section body embeds the full nav list so
/// that `sections_metadata` can extract it; per-section responses don't
/// need that redundancy.
pub fn strip_sections_from_section_payload(value: &mut serde_json::Value) {
    if let Some(obj) = value.as_object_mut() {
        obj.remove("sections");
    }
}

/// Reports viewer mode (live/file/upload-only, compare attached, etc.).
async fn mode(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let loaded = !state.sections.read().is_empty() || state.is_trimmed_report();
    // The static-site bundle reports "direct" for its own URL input;
    // the binary viewer never reports "direct" — URL loads always go
    // through the local proxy.
    let url_loading = if state.proxy.enabled() {
        "proxy"
    } else {
        "disabled"
    };
    Json(serde_json::json!({
        "live": state.live.load(Ordering::Relaxed),
        // An opened archive file that was not finalized when opened, and is
        // still followed: the page refreshes as in live mode and keeps its
        // file-mode UI.
        "following": state.following(),
        "loaded": loaded,
        "compare_mode": state.captures.experiment_attached(),
        "report": state.is_trimmed_report(),
        "category": state.category_name.read().clone(),
        "url_loading": url_loading,
    }))
}

async fn systeminfo_handler(
    State(state): State<Arc<AppState>>,
    Query(p): Query<CaptureParam>,
) -> Response {
    match state.captures.systeminfo_by_id(p.capture_str()) {
        Some(json) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            json,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn selection_handler(State(state): State<Arc<AppState>>) -> Response {
    match &*state.selection.read() {
        Some(json) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            json.clone(),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Navigation list + global capture params; no section bodies.
async fn sections_handler(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    super::metadata::refresh_combined_members(&state);
    Json(serde_json::json!({
        "status": "success",
        "data": state.sections_metadata(),
    }))
}

async fn file_metadata_handler(
    State(state): State<Arc<AppState>>,
    Query(p): Query<CaptureParam>,
) -> Response {
    let body = state
        .captures
        .file_metadata_by_id(p.capture_str())
        .unwrap_or_else(|| "{}".to_string());
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
        .into_response()
}

/// The attached captures, anchor first, in display order:
/// `[{ "id": "baseline", "alias": "redis" }, ...]`.
///
/// The frontend enumerates this to know what an N-way overlay should draw.
/// The browser's `WasmCaptureRegistry::captures()` is the same contract; this
/// is the server side of it.
async fn captures_handler(State(state): State<Arc<AppState>>) -> Response {
    let list: Vec<serde_json::Value> = state
        .captures
        .capture_ids()
        .into_iter()
        .map(|id| {
            let alias = state
                .captures
                .alias_by_id(&id)
                .unwrap_or_else(|| id.clone());
            serde_json::json!({ "id": id, "alias": alias })
        })
        .collect();
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string()),
    )
        .into_response()
}

// ── Metric catalog ────────────────────────────────────────────────────

#[derive(serde::Deserialize)]
struct MetricsParam {
    #[serde(default)]
    capture: Option<String>,
    #[serde(default)]
    source: Option<String>,
}

async fn metrics_handler(
    State(state): State<Arc<AppState>>,
    Query(p): Query<MetricsParam>,
) -> Response {
    on_query_slot(&state, move |state| {
        let capture_id = p
            .capture
            .as_deref()
            .unwrap_or(capture_registry::BASELINE_ID);
        let Some(data) = state.captures.get_by_id(capture_id) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let source = p.source.clone().unwrap_or_else(|| data.source());
        let descriptions = state
            .captures
            .file_metadata_by_id(capture_id)
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .map(|v| dashboard::metric_catalog::resolve_descriptions(&v, &source))
            .unwrap_or_default();
        let metrics = dashboard::metric_catalog::assemble_catalog(
            data.as_ref(),
            &descriptions,
            p.source.as_deref(),
        );
        let body = dashboard::metric_catalog::MetricsResponse { source, metrics };
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            serde_json::to_string(&body).unwrap(),
        )
            .into_response()
    })
    .await
}

// ── Sample timestamps (jitter visualization) ───────────────────────────

#[derive(serde::Serialize)]
struct TimestampsResponse {
    source: String,
    timestamps: Vec<u64>,
}

async fn timestamps_handler(
    State(state): State<Arc<AppState>>,
    Query(p): Query<MetricsParam>,
) -> Response {
    let capture_id = p
        .capture
        .clone()
        .unwrap_or_else(|| capture_registry::BASELINE_ID.to_string());
    on_query_slot(&state, move |state| {
        let Some(data) = state.captures.get_by_id(capture_id.as_str()) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let source = p.source.clone().unwrap_or_else(|| data.source());
        let timestamps = data.sample_timestamps();
        Json(TimestampsResponse { source, timestamps }).into_response()
    })
    .await
}

// ── PromQL handlers ───────────────────────────────────────────────────

#[derive(serde::Deserialize)]
struct QueryParams {
    query: String,
    time: Option<f64>,
    #[serde(default)]
    capture: Option<String>,
    /// Refused when present: an instant query reads every source
    /// (metriken-query's `MetricsSource::query` takes no options).
    #[serde(default)]
    scope: Option<String>,
}

#[derive(serde::Deserialize, Default)]
pub(super) struct RangeQueryParams {
    pub(super) query: String,
    pub(super) start: f64,
    pub(super) end: f64,
    pub(super) step: f64,
    #[serde(default)]
    pub(super) capture: Option<String>,
    /// `display` selects the decimated boxplot response (binary). Absent =
    /// today's PromQL-compatible JSON matrix.
    #[serde(default)]
    pub(super) format: Option<String>,
    /// Point budget per series for display mode. Default 500.
    #[serde(default)]
    pub(super) points: Option<usize>,
    /// Inner-band quantiles as `"lo,hi"` (e.g. `"0.25,0.75"`). Default IQR.
    #[serde(default)]
    pub(super) band: Option<String>,
    /// Rate time-alignment mode: `"raw"` for real sample timestamps; absent or
    /// anything else is the default grid-aligned mode.
    #[serde(default)]
    pub(super) rate_mode: Option<String>,
    /// The sources the query reads, as uuids separated by commas
    /// (`display_wire::parse_scope`); absent reads every source.
    #[serde(default)]
    pub(super) scope: Option<String>,
}

/// The parameters of `/api/v1/fidelity`: those of the chart's range query,
/// with `start` and `end` the part of it in view (a zoomed chart's window),
/// and `drawn_start`/`drawn_end` the range the chart's data was fetched
/// over, when it differs (the display bucket width is that of the drawn
/// data). `points` is the display budget, absent for a plain range query.
#[derive(serde::Deserialize, Default)]
pub(super) struct FidelityParams {
    pub(super) query: String,
    pub(super) start: f64,
    pub(super) end: f64,
    pub(super) step: f64,
    #[serde(default)]
    pub(super) capture: Option<String>,
    #[serde(default)]
    pub(super) points: Option<usize>,
    #[serde(default)]
    pub(super) rate_mode: Option<String>,
    #[serde(default)]
    pub(super) scope: Option<String>,
    #[serde(default)]
    pub(super) drawn_start: Option<f64>,
    #[serde(default)]
    pub(super) drawn_end: Option<f64>,
}

impl RangeQueryParams {
    /// The query's options ([`display_wire::query_options`]); a scope that
    /// does not parse is a `bad_data` error.
    fn options(&self) -> Result<metriken_query::QueryOptions, Box<Response>> {
        display_wire::query_options(self.rate_mode.as_deref(), self.scope.as_deref()).map_err(|e| {
            Box::new(
                ApiResponse::<serde_json::Value>::err(format!("invalid scope: {e}"), "bad_data")
                    .into_response(),
            )
        })
    }
}

/// Run `f`, which reads the recording, on tokio's blocking pool once one of
/// the viewer's query slots ([`AppState::queries`]) is free. The async
/// workers stay free for requests that do not read the recording, and a slow
/// query holds one slot rather than the server. The slot is held until `f`
/// returns, including after the client disconnects. A panic in `f` releases
/// it and is raised again in the handler.
pub(super) async fn on_query_slot<T, F>(state: &Arc<AppState>, f: F) -> T
where
    T: Send + 'static,
    F: FnOnce(&AppState) -> T + Send + 'static,
{
    let permit = Arc::clone(&state.queries)
        .acquire_owned()
        .await
        .expect("the query semaphore is never closed");
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f(&state)
    })
    .await
    .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
}

/// Run `f` against the resolved capture's data source; on a missing
/// capture, return a `capture_not_found` ApiResponse.
fn run_query<T, F>(state: &AppState, capture: Option<&str>, f: F) -> Json<ApiResponse<T>>
where
    T: serde::Serialize,
    F: FnOnce(&dyn metriken_query::MetricsSource) -> Result<T, QueryError>,
{
    let capture = capture.unwrap_or(capture_registry::BASELINE_ID);
    let Some(data) = state.captures.get_by_id(capture) else {
        return ApiResponse::err(
            format!("capture '{capture}' not attached"),
            "capture_not_found",
        );
    };
    match f(data.as_ref()) {
        Ok(result) => ApiResponse::ok(result),
        Err(e) => ApiResponse::err(e.to_string(), state::promql_error_type(&e)),
    }
}

async fn instant_query(
    Query(params): Query<QueryParams>,
    State(state): State<Arc<AppState>>,
) -> Response {
    if params.scope.is_some() {
        return ApiResponse::<serde_json::Value>::err(
            "an instant query takes no scope; use /api/v1/query_range".to_string(),
            "bad_data",
        )
        .into_response();
    }
    on_query_slot(&state, move |state| {
        run_query(state, params.capture.as_deref(), |data| {
            data.query(&params.query, params.time)
        })
        .into_response()
    })
    .await
}

async fn range_query(
    Query(params): Query<RangeQueryParams>,
    State(state): State<Arc<AppState>>,
) -> Response {
    on_query_slot(&state, move |state| {
        if params.format.as_deref() == Some("display") {
            return range_query_display(state, &params);
        }
        let qopts = match params.options() {
            Ok(qopts) => qopts,
            Err(response) => return *response,
        };
        run_query(state, params.capture.as_deref(), |data| {
            data.query_range_opts(&params.query, params.start, params.end, params.step, &qopts)
        })
        .into_response()
    })
    .await
}

/// The sampling fidelity of a chart's query (`dashboard::fidelity`): the
/// parameters of the range query the chart makes, over the part of it in
/// view ([`FidelityParams`]). The WASM viewer answers the same from
/// `Viewer::fidelity`.
async fn fidelity_handler(
    Query(params): Query<FidelityParams>,
    State(state): State<Arc<AppState>>,
) -> Response {
    on_query_slot(&state, move |state| {
        fidelity_response(state, &params).into_response()
    })
    .await
}

pub(super) fn fidelity_response(
    state: &AppState,
    params: &FidelityParams,
) -> Json<ApiResponse<dashboard::fidelity::Fidelity>> {
    let qopts =
        match display_wire::query_options(params.rate_mode.as_deref(), params.scope.as_deref()) {
            Ok(qopts) => qopts,
            Err(e) => return ApiResponse::err(format!("invalid scope: {e}"), "bad_data"),
        };
    run_query(state, params.capture.as_deref(), |data| {
        dashboard::fidelity::fidelity(
            data,
            &params.query,
            params.start,
            params.end,
            params.step,
            dashboard::fidelity::display(
                params.points,
                params.start,
                params.end,
                params.drawn_start,
                params.drawn_end,
            ),
            &qopts,
        )
    })
}

/// Display-mode range query: decimate to per-bucket boxplots and return the
/// binary columnar wire format. The query + encoding live in the shared
/// `dashboard::display_wire` so the WASM viewer produces byte-identical bodies.
/// Non-`Series` results (scalar/vector) fall back to JSON.
fn range_query_display(state: &AppState, params: &RangeQueryParams) -> Response {
    let qopts = match params.options() {
        Ok(qopts) => qopts,
        Err(response) => return *response,
    };
    let capture = params
        .capture
        .as_deref()
        .unwrap_or(capture_registry::BASELINE_ID);
    let Some(data) = state.captures.get_by_id(capture) else {
        return ApiResponse::<serde_json::Value>::err(
            format!("capture '{capture}' not attached"),
            "capture_not_found",
        )
        .into_response();
    };
    match display_wire::display_query(
        data.as_ref(),
        &params.query,
        params.start,
        params.end,
        params.step,
        params.points.unwrap_or(500),
        display_wire::parse_band(params.band.as_deref()),
        &qopts,
    ) {
        Ok(display_wire::DisplayWire::Binary(buf)) => {
            ([(header::CONTENT_TYPE, "application/octet-stream")], buf).into_response()
        }
        Ok(display_wire::DisplayWire::Json(result)) => ApiResponse::ok(result).into_response(),
        Err(e) => {
            ApiResponse::<serde_json::Value>::err(e.to_string(), state::promql_error_type(&e))
                .into_response()
        }
    }
}

async fn label_names(State(_state): State<Arc<AppState>>) -> Json<ApiResponse<Vec<String>>> {
    let labels = [
        "__name__",
        "direction",
        "op",
        "state",
        "reason",
        "id",
        "name",
        "sampler",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    ApiResponse::ok(labels)
}

async fn label_values(
    AxumPath(name): AxumPath<String>,
    State(_state): State<Arc<AppState>>,
) -> Json<ApiResponse<Vec<String>>> {
    let values: Vec<String> = match name.as_str() {
        "direction" => ["transmit", "receive", "to", "from"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        "op" => vec!["read".to_string(), "write".to_string()],
        "state" => vec!["user".to_string(), "system".to_string()],
        _ => vec![],
    };
    ApiResponse::ok(values)
}

async fn metadata(
    State(state): State<Arc<AppState>>,
    Query(p): Query<CaptureParam>,
) -> Json<ApiResponse<serde_json::Value>> {
    super::metadata::refresh_combined_members(&state);
    let capture = p.capture_str();
    let Some(data) = state.captures.get_by_id(capture) else {
        return ApiResponse::err(
            format!("capture '{capture}' not attached"),
            "capture_not_found",
        );
    };
    // time_range is in seconds; metadata endpoint returns seconds too.
    let (min_time, max_time) = data.time_range().unwrap_or((0.0, 0.0));
    // Normalize a degenerate interval (0 for a metadata-less capture,
    // f64::MAX for an empty multi-file reader) to 0.0 so the frontend's
    // `interval || 1` fallback engages instead of producing an absurd step.
    let interval = data.interval();
    let interval = if interval.is_finite() && interval > 0.0 {
        interval
    } else {
        0.0
    };
    let filename = state.captures.filename_by_id(capture);
    let mut meta = serde_json::json!({
        "minTime": min_time,
        "maxTime": max_time,
        "interval": interval,
        "filename": filename,
    });
    // A live recording that has stopped says why, so the page can stop
    // presenting the view as live.
    if capture == capture_registry::BASELINE_ID {
        if let Some(why) = state.live_session.lock().as_ref().and_then(|s| s.stopped()) {
            meta["liveError"] = serde_json::json!(why);
        }
        // Whether a followed archive file is still followed. The page stops
        // refreshing once this is false or absent (the file was finalized or
        // removed, or the baseline was replaced). A file whose writer has
        // stopped stays followed, at a longer wait.
        if state.follow.lock().is_some() {
            meta["following"] = serde_json::json!(state.following());
        }
    }
    if let Some(alias) = state.captures.alias_by_id(capture) {
        meta["alias"] = serde_json::json!(alias);
    }
    if capture == capture_registry::BASELINE_ID {
        if let Some(checksum) = &*state.file_checksum.read() {
            meta["fileChecksum"] = serde_json::json!(checksum);
        }
    }
    ApiResponse::ok(meta)
}

// ── Static asset serving (release builds) ─────────────────────────────

#[cfg(not(feature = "developer-mode"))]
/// A stable ETag for an embedded asset: a hash of its bytes (deterministic —
/// `DefaultHasher::new()` has fixed keys), so it changes exactly when the
/// content does.
#[cfg(not(feature = "developer-mode"))]
fn etag_for(bytes: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("\"{:016x}\"", hasher.finish())
}

/// Serve an embedded asset with an ETag + `Cache-Control: no-cache`, honoring
/// `If-None-Match` with a `304` so the browser revalidates on every load and
/// never serves a stale/mixed ES-module set after a rebuild. The assets
/// previously shipped with no validators, so a soft refresh could load old
/// bytes for some modules and new for others.
#[cfg(not(feature = "developer-mode"))]
fn asset_response(bytes: &'static [u8], content_type: &'static str, req: &HeaderMap) -> Response {
    let etag = etag_for(bytes);
    let matched = req
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|v| v == etag)
        .unwrap_or(false);
    if matched {
        return (
            StatusCode::NOT_MODIFIED,
            [
                (header::ETAG, etag),
                (header::CACHE_CONTROL, "no-cache".to_string()),
            ],
        )
            .into_response();
    }
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type.to_string()),
            (header::ETAG, etag),
            (header::CACHE_CONTROL, "no-cache".to_string()),
        ],
        bytes.to_vec(),
    )
        .into_response()
}

#[cfg(not(feature = "developer-mode"))]
async fn index(headers: HeaderMap) -> Response {
    let Some(asset) = ASSETS.get_file("index.html") else {
        tracing::error!("index.html missing from build");
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain")],
            "404 Not Found",
        )
            .into_response();
    };
    asset_response(asset.contents(), "text/html", &headers)
}

/// `/lib/charts/` and `/lib/charts.css` are the metriken-charts crate's
/// `assets/charts/` and `assets/charts.css`; the rest of `/lib` is
/// `src/viewer/assets/lib`.
#[cfg(not(feature = "developer-mode"))]
async fn lib(uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path();
    let rel = path.trim_start_matches('/');
    let asset = if rel == "charts.css" || rel.starts_with("charts/") {
        metriken_charts::ASSETS.get_file(rel)
    } else {
        ASSETS.get_file(format!("lib{path}"))
    };
    let Some(asset) = asset else {
        tracing::error!("path: {path} does not map to a static resource");
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain")],
            "404 Not Found",
        )
            .into_response();
    };
    let content_type = match path.rsplit('.').next() {
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("html") => "text/html",
        Some("json") => "application/json",
        _ => "text/plain",
    };
    asset_response(asset.contents(), content_type, &headers)
}

#[cfg(all(test, not(feature = "developer-mode")))]
mod lib_tests {
    use super::*;

    async fn get(path: &str) -> (StatusCode, Option<String>, Vec<u8>) {
        let resp = lib(path.parse().unwrap(), HeaderMap::new()).await;
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .map(|v| v.to_str().unwrap().to_string());
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, content_type, body.to_vec())
    }

    #[tokio::test]
    async fn charts_are_served_from_metriken_charts() {
        for (path, file, content_type) in [
            ("/charts/chart.js", "charts/chart.js", "text/javascript"),
            (
                "/charts/util/units.js",
                "charts/util/units.js",
                "text/javascript",
            ),
            ("/charts.css", "charts.css", "text/css"),
        ] {
            let (status, ct, body) = get(path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_eq!(ct.as_deref(), Some(content_type), "{path}");
            assert_eq!(
                body,
                metriken_charts::ASSETS.get_file(file).unwrap().contents(),
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn the_rest_of_lib_is_served_from_the_viewer_assets() {
        let (status, _, body) = get("/data.js").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, ASSETS.get_file("lib/data.js").unwrap().contents());
        assert!(ASSETS.get_dir("lib/charts").is_none());
    }

    #[tokio::test]
    async fn a_missing_file_is_not_found() {
        for path in ["/charts/missing.js", "/missing.js", "/chartsx.css"] {
            assert_eq!(get(path).await.0, StatusCode::NOT_FOUND, "{path}");
        }
    }
}

#[cfg(test)]
mod live_error_tests {
    use super::*;
    use crate::viewer::live::LiveSession;
    use ::dashboard::TemplateRegistry;

    async fn metadata_of(state: Arc<AppState>) -> serde_json::Value {
        let Json(resp) = metadata(State(state), Query(CaptureParam { capture: None })).await;
        serde_json::to_value(resp).unwrap()["data"].clone()
    }

    fn state_with(session: LiveSession) -> Arc<AppState> {
        let state = AppState::new(session.reader(), TemplateRegistry::empty());
        state.install_live(session);
        Arc::new(state)
    }

    /// The page learns that a live recording stopped from the baseline's
    /// metadata, and a recording that is running reports nothing.
    #[tokio::test]
    async fn a_stopped_live_recording_is_reported_in_the_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live.dendro");
        crate::dendro_copy::fixtures::recorded(&path, 3, false);

        let stopped = state_with(LiveSession::for_test(
            &path,
            Some("the agent can no longer serve /metrics/stream: HTTP 404".to_string()),
        ));
        assert_eq!(
            metadata_of(stopped).await["liveError"],
            "the agent can no longer serve /metrics/stream: HTTP 404"
        );

        let running = state_with(LiveSession::for_test(&path, None));
        assert!(metadata_of(running).await.get("liveError").is_none());
    }
}

#[cfg(test)]
mod follow_tests {
    use super::*;

    fn view(path: &std::path::Path) -> Arc<AppState> {
        let matches = crate::viewer::command().get_matches_from(["view", path.to_str().unwrap()]);
        let config = crate::viewer::Config::try_from(matches).unwrap();
        Arc::new(crate::viewer::init_file_mode(
            &config,
            path,
            &::dashboard::TemplateRegistry::empty(),
            metriken_storage::BufferPool::new(64 << 20),
        ))
    }

    /// A range query's `scope` (its sources' uuids) reads only those
    /// sources, on the JSON and the display path; without one it reads every
    /// recording of the combined archive.
    #[tokio::test]
    async fn a_range_query_reads_its_scope() {
        use rez::fixtures::{one_run, Recording};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run.dendro");
        let host = |labels| Recording {
            labels,
            metadata: &[("source", "rezolus")],
            cpus: 2,
            busy_ns: 500_000_000,
            counter: None,
        };
        one_run(
            &path,
            &[
                host(&[("source", "rezolus"), ("host", "h1")]),
                host(&[("source", "rezolus"), ("host", "h2")]),
            ],
        );
        let recordings = rez::reader::RezReader::open_recordings(
            &path,
            metriken_storage::BufferPool::new(16 << 20),
        )
        .unwrap();
        let h2: Vec<String> = recordings
            .iter()
            .find(|(labels, _)| labels.get("host").map(String::as_str) == Some("h2"))
            .map(|(_, r)| r.sources().iter().filter_map(|s| s.uuid.clone()).collect())
            .unwrap();
        let (start, end) = metriken_query::MetricsSource::time_range(&recordings[0].1).unwrap();
        let state = view(&path);
        let params = |scope: Option<&str>, format: Option<&str>| RangeQueryParams {
            query: "cpu_cores".to_string(),
            start,
            end,
            step: 1.0,
            capture: None,
            format: format.map(str::to_string),
            points: Some(100),
            band: None,
            rate_mode: None,
            scope: scope.map(str::to_string),
        };
        let run = |scope: Option<&str>, format: Option<&str>| {
            let request = Query(params(scope, format));
            let state = State(Arc::clone(&state));
            async move {
                let response = range_query(request, state).await;
                let binary = response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .is_some_and(|t| t == "application/octet-stream");
                let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                (binary, body)
            }
        };
        let hosts = |series: &serde_json::Value| -> Vec<String> {
            let mut hosts: Vec<String> = series
                .as_array()
                .unwrap_or_else(|| panic!("{series}"))
                .iter()
                .map(|s| s["metric"]["host"].as_str().unwrap().to_string())
                .collect();
            hosts.sort();
            hosts
        };
        let json = |bytes: &[u8]| -> serde_json::Value { serde_json::from_slice(bytes).unwrap() };
        let h2 = h2.join(",");
        for (scope, want) in [(None, vec!["h1", "h2"]), (Some(h2.as_str()), vec!["h2"])] {
            let (_, body) = run(scope, None).await;
            assert_eq!(hosts(&json(&body)["data"]["result"]), want, "{scope:?}");
            // The display body's header lists its series.
            let (binary, body) = run(scope, Some("display")).await;
            assert!(binary, "{}", String::from_utf8_lossy(&body));
            let len = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
            assert_eq!(hosts(&json(&body[4..4 + len])["series"]), want, "{scope:?}");
        }
        // A scope naming no source is refused, not read as every source, on
        // both paths; an instant query refuses any scope.
        for format in [None, Some("display")] {
            let (_, body) = run(Some(""), format).await;
            assert_eq!(json(&body)["errorType"], "bad_data", "{format:?}");
        }
        let instant = instant_query(
            Query(QueryParams {
                query: "cpu_cores".to_string(),
                time: None,
                capture: None,
                scope: Some(h2.clone()),
            }),
            State(Arc::clone(&state)),
        )
        .await;
        let body = axum::body::to_bytes(instant.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(json(&body)["errorType"], "bad_data");
    }

    async fn mode_and_metadata(state: Arc<AppState>) -> (serde_json::Value, serde_json::Value) {
        let Json(mode) = mode(State(Arc::clone(&state))).await;
        let Json(meta) = metadata(State(state), Query(CaptureParam { capture: None })).await;
        (mode, serde_json::to_value(meta).unwrap()["data"].clone())
    }

    /// The page learns that a file is followed from `following` in the mode
    /// response, which is distinct from `live`, and from the baseline's
    /// metadata, which says when the follow has ended.
    #[tokio::test]
    async fn a_followed_file_is_reported_apart_from_live_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("buffer.dendro");
        crate::dendro_copy::fixtures::recorded(&path, 3, false);
        let (mode, meta) = mode_and_metadata(view(&path)).await;
        assert_eq!(mode["following"], true);
        assert_eq!(mode["live"], false);
        assert_eq!(meta["following"], true);

        let done = dir.path().join("done.dendro");
        crate::dendro_copy::fixtures::recorded(&done, 3, true);
        let (mode, meta) = mode_and_metadata(view(&done)).await;
        assert_eq!(mode["following"], false);
        assert!(meta.get("following").is_none());
    }
}

#[cfg(test)]
mod query_slot_tests {
    use super::*;
    use metriken_query::{MetricsSource, QueryResult};
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    /// An empty recording whose reads wait, once inside it, until the test
    /// releases them or 5 s pass. The wait is bounded so that a handler that
    /// blocks the async worker fails the test instead of hanging it.
    struct Gated {
        inner: metriken_query::MemoryStore,
        entered: mpsc::SyncSender<()>,
        release: parking_lot::Mutex<mpsc::Receiver<()>>,
        /// Panic in the next read instead of waiting.
        panic_once: AtomicBool,
    }

    impl Gated {
        fn wait(&self) {
            if self.panic_once.swap(false, Ordering::Relaxed) {
                panic!("a query that panics");
            }
            self.entered.send(()).unwrap();
            let _ = self.release.lock().recv_timeout(Duration::from_secs(5));
        }
    }

    impl MetricsSource for Gated {
        fn query_range_opts(
            &self,
            expr: &str,
            start: f64,
            end: f64,
            step: f64,
            opts: &metriken_query::QueryOptions,
        ) -> Result<QueryResult, QueryError> {
            self.wait();
            self.inner.query_range_opts(expr, start, end, step, opts)
        }
        fn query_range_display_opts(
            &self,
            expr: &str,
            start: f64,
            end: f64,
            step: f64,
            opts: &metriken_query::DisplayOptions,
            qopts: &metriken_query::QueryOptions,
        ) -> Result<metriken_query::DisplayResult, QueryError> {
            self.wait();
            self.inner
                .query_range_display_opts(expr, start, end, step, opts, qopts)
        }
        fn query(&self, expr: &str, time: Option<f64>) -> Result<QueryResult, QueryError> {
            self.wait();
            MetricsSource::query(&self.inner, expr, time)
        }
        fn sample_timestamps(&self) -> Vec<u64> {
            self.wait();
            MetricsSource::sample_timestamps(&self.inner)
        }
        fn metric_unit(&self, name: &str) -> Option<String> {
            self.wait();
            MetricsSource::metric_unit(&self.inner, name)
        }
        fn counter_names(&self) -> Vec<String> {
            self.wait();
            MetricsSource::counter_names(&self.inner)
        }
        fn columns(&self, query: &str) -> Result<HashSet<String>, QueryError> {
            MetricsSource::columns(&self.inner, query)
        }
        fn time_range(&self) -> Option<(f64, f64)> {
            MetricsSource::time_range(&self.inner)
        }
        fn interval(&self) -> f64 {
            MetricsSource::interval(&self.inner)
        }
        fn source(&self) -> String {
            MetricsSource::source(&self.inner)
        }
        fn version(&self) -> String {
            MetricsSource::version(&self.inner)
        }
        fn filename(&self) -> Option<String> {
            MetricsSource::filename(&self.inner)
        }
        fn metadata_get(&self, key: &str) -> Option<String> {
            MetricsSource::metadata_get(&self.inner, key)
        }
        fn file_metadata(&self) -> HashMap<String, String> {
            MetricsSource::file_metadata(&self.inner)
        }
        fn gauge_names(&self) -> Vec<String> {
            MetricsSource::gauge_names(&self.inner)
        }
        fn histogram_names(&self) -> Vec<String> {
            MetricsSource::histogram_names(&self.inner)
        }
        fn counter_labels(&self, name: &str) -> Vec<BTreeMap<String, String>> {
            MetricsSource::counter_labels(&self.inner, name)
        }
        fn gauge_labels(&self, name: &str) -> Vec<BTreeMap<String, String>> {
            MetricsSource::gauge_labels(&self.inner, name)
        }
        fn histogram_labels(&self, name: &str) -> Vec<BTreeMap<String, String>> {
            MetricsSource::histogram_labels(&self.inner, name)
        }
        fn gauge_histogram_names(&self) -> Vec<String> {
            MetricsSource::gauge_histogram_names(&self.inner)
        }
        fn gauge_histogram_labels(&self, name: &str) -> Vec<BTreeMap<String, String>> {
            MetricsSource::gauge_histogram_labels(&self.inner, name)
        }
        fn time_range_ns(&self) -> Option<(u64, u64)> {
            MetricsSource::time_range_ns(&self.inner)
        }
    }

    type Entered = Arc<parking_lot::Mutex<mpsc::Receiver<()>>>;

    /// A one-slot state over a [`Gated`] recording, with the channels that
    /// see a read enter and release it.
    fn gated() -> (Arc<AppState>, Entered, mpsc::Sender<()>, Arc<Gated>) {
        let (entered_tx, entered) = mpsc::sync_channel(4);
        let (release, release_rx) = mpsc::channel();
        let gated = Arc::new(Gated {
            inner: metriken_query::MemoryStore::builder().build(),
            entered: entered_tx,
            release: parking_lot::Mutex::new(release_rx),
            panic_once: AtomicBool::new(false),
        });
        let mut state = AppState::new(
            Arc::clone(&gated) as Arc<dyn MetricsSource>,
            ::dashboard::TemplateRegistry::empty(),
        );
        state.set_query_concurrency(1);
        (
            Arc::new(state),
            Arc::new(parking_lot::Mutex::new(entered)),
            release,
            gated,
        )
    }

    async fn wait_entered(entered: &Entered) {
        let entered = Arc::clone(entered);
        tokio::task::spawn_blocking(move || entered.lock().recv_timeout(Duration::from_secs(5)))
            .await
            .unwrap()
            .expect("a read enters the recording");
    }

    fn range(format: Option<&str>) -> Query<RangeQueryParams> {
        Query(RangeQueryParams {
            query: "up".to_string(),
            start: 0.0,
            end: 10.0,
            step: 1.0,
            capture: None,
            format: format.map(str::to_string),
            points: None,
            band: None,
            rate_mode: None,
            scope: None,
        })
    }

    /// Each handler that reads the recording, as a spawned request.
    fn request(kind: usize, state: &Arc<AppState>) -> tokio::task::JoinHandle<Response> {
        let state = State(Arc::clone(state));
        let metrics = || {
            Query(MetricsParam {
                source: None,
                capture: None,
            })
        };
        match kind {
            0 => tokio::spawn(instant_query(
                Query(QueryParams {
                    query: "up".to_string(),
                    time: None,
                    capture: None,
                    scope: None,
                }),
                state,
            )),
            1 => tokio::spawn(range_query(range(None), state)),
            2 => tokio::spawn(range_query(range(Some("display")), state)),
            3 => tokio::spawn(metrics_handler(state, metrics())),
            _ => tokio::spawn(timestamps_handler(state, metrics())),
        }
    }

    /// A request that is reading the recording holds one query slot, not the
    /// server: on a single async worker, a request that does not read the
    /// recording is answered meanwhile, and with one slot a second request
    /// that reads it waits for the first. For each handler that reads it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_query_holds_a_slot_and_not_the_server() {
        for kind in 0..5 {
            let (state, entered, release, _) = gated();
            let first = request(kind, &state);
            wait_entered(&entered).await;

            // Spawned, so it needs the async worker as a request does.
            let Json(mode) = tokio::time::timeout(
                Duration::from_secs(1),
                tokio::spawn(mode(State(Arc::clone(&state)))),
            )
            .await
            .unwrap_or_else(|_| panic!("handler {kind}: mode is not answered"))
            .unwrap();
            assert!(mode.is_object());

            let second = request(kind, &state);
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(
                entered.lock().try_recv().is_err(),
                "handler {kind}: the second request waits for the slot"
            );

            release.send(()).unwrap();
            first.await.unwrap();
            wait_entered(&entered).await;
            release.send(()).unwrap();
            second.await.unwrap();
        }
    }

    /// Uploads, attaches and detaches read the recording they load, so each
    /// waits for a query slot while a query holds the only one, and the
    /// async worker still answers a request that does not read it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn uploads_attaches_and_detaches_wait_for_a_slot() {
        use crate::viewer::actions;
        for kind in 0..3 {
            let (state, entered, release, _) = gated();
            let first = request(1, &state);
            wait_entered(&entered).await;

            let st = State(Arc::clone(&state));
            let bytes = axum::body::Bytes::from_static(b"not a recording");
            let action = match kind {
                0 => tokio::spawn(async move {
                    actions::upload_parquet(st, axum::http::HeaderMap::new(), bytes)
                        .await
                        .into_response()
                }),
                1 => tokio::spawn(actions::attach_experiment(
                    st,
                    axum::http::HeaderMap::new(),
                    bytes,
                )),
                _ => tokio::spawn(actions::detach_experiment(st)),
            };
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(!action.is_finished(), "action {kind}: waits for the slot");
            let Json(mode) = tokio::time::timeout(
                Duration::from_secs(1),
                tokio::spawn(mode(State(Arc::clone(&state)))),
            )
            .await
            .unwrap_or_else(|_| panic!("action {kind}: mode is not answered"))
            .unwrap();
            assert!(mode.is_object());

            // Release the query, then every read the action makes.
            release.send(()).unwrap();
            first.await.unwrap();
            let drain = {
                let entered = Arc::clone(&entered);
                std::thread::spawn(move || {
                    while entered
                        .lock()
                        .recv_timeout(Duration::from_millis(500))
                        .is_ok()
                    {
                        let _ = release.send(());
                    }
                })
            };
            tokio::time::timeout(Duration::from_secs(5), action)
                .await
                .unwrap_or_else(|_| panic!("action {kind}: finishes once the slot is free"))
                .unwrap();
            drain.join().unwrap();
        }
    }

    /// Save as Report builds in a query slot: it waits while a query holds
    /// the only one, and the async worker answers other requests meanwhile.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_report_save_waits_for_a_slot() {
        use crate::viewer::actions;
        let (state, entered, release, _) = gated();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("not-a-recording");
        std::fs::write(&path, b"not a recording").unwrap();
        *state.parquet_path.write() = Some(path);

        let first = request(1, &state);
        wait_entered(&entered).await;
        let save = tokio::spawn(actions::save_with_selection(
            State(Arc::clone(&state)),
            r#"{"entries":[],"trim_columns":false}"#.to_string(),
        ));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!save.is_finished(), "the save waits for the slot");
        let Json(mode) = tokio::time::timeout(
            Duration::from_secs(1),
            tokio::spawn(mode(State(Arc::clone(&state)))),
        )
        .await
        .expect("mode is answered")
        .unwrap();
        assert!(mode.is_object());

        release.send(()).unwrap();
        first.await.unwrap();
        let response = tokio::time::timeout(Duration::from_secs(5), save)
            .await
            .expect("the save finishes once the slot is free")
            .unwrap();
        assert_eq!(
            response.status(),
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "a file that is not a recording fails to build"
        );
    }

    /// A detach dropped while it waits for a slot changes nothing, and an
    /// attach that waited behind another finds the experiment attached.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn waiting_detaches_and_attaches_check_the_state_they_change() {
        use crate::viewer::actions;
        let (state, entered, release, _) = gated();
        let experiment =
            || Arc::new(metriken_query::MemoryStore::builder().build()) as Arc<dyn MetricsSource>;
        state
            .captures
            .attach_experiment(experiment(), None, None, None);

        let first = request(1, &state);
        wait_entered(&entered).await;
        let detach = tokio::spawn(actions::detach_experiment(State(Arc::clone(&state))));
        tokio::time::sleep(Duration::from_millis(200)).await;
        detach.abort();
        let _ = detach.await;
        assert!(
            state.captures.experiment_attached(),
            "a detach dropped before its slot leaves the experiment"
        );

        // Detached while the attach waits: the attach passes its first check.
        state.captures.detach_experiment();
        let attach = tokio::spawn(actions::attach_experiment(
            State(Arc::clone(&state)),
            axum::http::HeaderMap::new(),
            axum::body::Bytes::from_static(b"not a recording"),
        ));
        tokio::time::sleep(Duration::from_millis(200)).await;
        state
            .captures
            .attach_experiment(experiment(), None, None, None);
        release.send(()).unwrap();
        first.await.unwrap();
        let response = tokio::time::timeout(Duration::from_secs(5), attach)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
    }

    /// A query that panics gives its slot back: with one slot, the next
    /// query runs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_query_that_panics_gives_its_slot_back() {
        let (state, entered, release, gated) = gated();
        gated.panic_once.store(true, Ordering::Relaxed);
        assert!(
            request(0, &state).await.is_err(),
            "the panic reaches the handler"
        );
        let next = request(0, &state);
        wait_entered(&entered).await;
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), next)
            .await
            .expect("the next query runs")
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rez::fixtures::{one_run, Recording};

    async fn served(state: &Arc<AppState>, section: &str) -> serde_json::Value {
        let response = data(
            State(Arc::clone(state)),
            AxumPath(format!("{section}.json")),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn plots(section: &serde_json::Value) -> impl Iterator<Item = &serde_json::Value> {
        section["groups"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["subgroups"].as_array().unwrap())
            .flat_map(|sg| sg["plots"].as_array().unwrap())
    }

    #[tokio::test]
    async fn experiment_errata_are_served_without_changing_the_section_cache() {
        for version in ["6.0.0", "5.19.0"] {
            let dir = tempfile::tempdir().unwrap();
            let baseline_path = dir.path().join("baseline.dendro");
            let experiment_path = dir.path().join("experiment.dendro");
            for (path, version) in [(&baseline_path, version), (&experiment_path, "5.19.0")] {
                one_run(
                    path,
                    &[Recording {
                        labels: &[("source", "rezolus")],
                        metadata: &[("source", "rezolus"), ("version", version)],
                        cpus: 1,
                        busy_ns: 250_000_000,
                        counter: Some(("network_bytes", 1000)),
                    }],
                );
            }
            let state = Arc::new(crate::viewer::combined_test::view(&baseline_path, &[]));
            let mut wasm = viewer::WasmCaptureRegistry::new();
            wasm.attach(
                "baseline",
                std::fs::read(&baseline_path).unwrap(),
                "baseline.dendro",
            )
            .unwrap();
            wasm.init_templates("baseline", "[]").unwrap();
            for section in ["overview", "network", "cpu"] {
                let before = served(&state, section).await;
                let route = format!("/{section}");
                let cached = state.sections.read().cached(&route).unwrap().clone();
                let cache_id = state.sections.read().id();
                let mut expected = cached.clone();
                strip_sections_from_section_payload(&mut expected);
                assert_eq!(before, expected, "single-capture response is unchanged");
                for plot in plots(&before) {
                    for e in plot["errata"].as_array().into_iter().flatten() {
                        assert_eq!(e["capture"], "baseline");
                    }
                }

                let (_, experiment) = crate::rez_reader::RezReader::open_recordings(
                    &experiment_path,
                    Arc::clone(&state.pool),
                )
                .unwrap()
                .remove(0);
                state
                    .captures
                    .attach_experiment(Arc::new(experiment), None, None, None);
                let comparison = served(&state, section).await;
                wasm.attach(
                    "experiment",
                    std::fs::read(&experiment_path).unwrap(),
                    "experiment.dendro",
                )
                .unwrap();
                let mut wasm_body: serde_json::Value =
                    serde_json::from_str(&wasm.get_section("baseline", section).unwrap()).unwrap();
                let mut server_body = comparison.clone();
                for body in [&mut server_body, &mut wasm_body] {
                    body.as_object_mut().unwrap().remove("filename");
                    body.as_object_mut().unwrap().remove("filesize");
                }
                assert_eq!(
                    wasm_body, server_body,
                    "server and WASM serve the same {section} comparison"
                );
                wasm.detach("experiment");
                let mut experiment_count = 0;
                for plot in plots(&comparison) {
                    let findings = plot["errata"].as_array();
                    let experiment: Vec<_> = findings
                        .into_iter()
                        .flatten()
                        .filter(|e| e["capture"] == "experiment")
                        .collect();
                    let affected = plot["promql_query"]
                        .as_str()
                        .unwrap()
                        .contains("network_bytes");
                    assert_eq!(experiment.len(), usize::from(affected), "{plot}");
                    let baseline_count = plot["errata"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|e| e["capture"] == "baseline")
                        .count();
                    assert_eq!(
                        baseline_count,
                        usize::from(affected && version == "5.19.0"),
                        "{plot}"
                    );
                    for e in experiment {
                        assert_eq!(e["metric"], "network_bytes");
                        assert_eq!(e["severity"], "misleading");
                        assert_eq!(e["condition"], "recorded by an agent before 5.20.1-alpha.3");
                        experiment_count += 1;
                    }
                }
                assert_eq!(experiment_count > 0, section != "cpu");
                assert_eq!(
                    served(&state, section).await,
                    comparison,
                    "no duplicate findings on a cache hit"
                );
                state.captures.detach_experiment();
                assert_eq!(served(&state, section).await, before);
                assert_eq!(state.sections.read().id(), cache_id);
                assert_eq!(state.sections.read().cached(&route), Some(&cached));
            }
        }
    }
}
