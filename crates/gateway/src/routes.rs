//! HTTP & WebSocket routing.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any_service, get, post};
use axum::{Json, Router, middleware};
use protocol::tools::CreateSessionInput;
use protocol::{
    GifExportRequest, RecordingSummary, SessionId, UpdateEnvironmentDefaultsInput,
    UpdateNetworkDefaultsInput, UpdateSessionNetworkInput,
};
use serde::{Deserialize, Serialize};
use tower_http::cors::{AllowHeaders, Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};

use crate::auth::{
    BearerToken, McpAuth, oauth_protected_resource, require_bearer, require_mcp_auth,
    require_ws_bearer,
};
use crate::mcp::make_streamable_http_service;
use crate::registry::SessionSummary;
use crate::session::{GatewayError, SessionManager};
use crate::ws::ws_handler;

#[derive(Debug, Clone)]
pub struct AppState {
    pub sessions: Arc<SessionManager>,
    pub token: Option<BearerToken>,
}

#[derive(Debug, Serialize)]
struct GatewayInfo {
    version: &'static str,
    auth_required: bool,
    gif_export_available: bool,
    default_network_mode: protocol::NetworkMode,
    default_encoding: String,
}

pub fn router(
    sessions: &Arc<SessionManager>,
    token: Option<BearerToken>,
    mcp_auth: McpAuth,
    web_dir: Option<PathBuf>,
    cors_origins: &[String],
) -> Router {
    let state = AppState {
        sessions: Arc::clone(sessions),
        token: token.clone(),
    };

    let info_route = Router::new()
        .route("/api/info", get(gateway_info))
        .with_state(state.clone());

    let api = Router::new()
        .route(
            "/api/settings/network",
            get(get_network_settings).put(put_network_settings),
        )
        .route(
            "/api/settings/environment",
            get(get_environment_settings).put(put_environment_settings),
        )
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route(
            "/api/sessions/{id}",
            get(get_session).delete(delete_session),
        )
        .route(
            "/api/sessions/{id}/network",
            get(get_session_network).patch(patch_session_network),
        )
        .route("/api/recordings", get(list_recordings))
        .route(
            "/api/recordings/{id}",
            get(get_recording).delete(delete_recording),
        )
        .route("/api/recordings/{id}/cast", get(get_recording_cast))
        .route("/api/recordings/{id}/gif", post(export_recording_gif))
        .route("/api/workspaces", get(list_workspaces_handler))
        .route(
            "/api/workspaces/{name}",
            axum::routing::delete(delete_workspace_handler),
        )
        .route("/api/workspaces/{name}/tree", get(workspace_tree_handler))
        .route("/api/workspaces/{name}/file", get(workspace_file_handler))
        .route(
            "/api/workspaces/{name}/download",
            get(workspace_download_handler),
        )
        .layer(middleware::from_fn_with_state(
            token.clone(),
            require_bearer,
        ))
        .with_state(state.clone());

    let ws_routes = Router::new()
        .route("/ws/session/{id}", get(ws_handler))
        .layer(middleware::from_fn_with_state(token, require_ws_bearer))
        .with_state(state);

    let mcp_service = make_streamable_http_service(Arc::clone(sessions), sessions.shutdown.clone());
    let mcp_routes = Router::new().route("/mcp", any_service(mcp_service)).layer(
        middleware::from_fn_with_state(mcp_auth.clone(), require_mcp_auth),
    );

    let oauth_routes = Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(oauth_protected_resource),
        )
        .with_state(mcp_auth);

    let mut app = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .merge(info_route)
        .merge(oauth_routes)
        .merge(api)
        .merge(ws_routes)
        .merge(mcp_routes);

    if let Some(dir) = web_dir {
        let index = dir.join("index.html");
        app = app.fallback_service(ServeDir::new(dir).fallback(ServeFile::new(index)));
    } else if crate::embedded::has_embedded_web() {
        app = app.fallback(crate::embedded::serve_embedded_web);
    }
    if let Some(cors) = build_cors_layer(cors_origins) {
        // Outer layer so browser `OPTIONS` preflight succeeds without `Authorization`.
        app = app.layer(cors);
    }
    app
}

async fn gateway_info(State(s): State<AppState>) -> Json<GatewayInfo> {
    Json(GatewayInfo {
        version: env!("CARGO_PKG_VERSION"),
        auth_required: s.token.is_some(),
        gif_export_available: s.sessions.gif_pool.is_available(),
        default_network_mode: s.sessions.default_network_mode(),
        default_encoding: s.sessions.default_encoding().to_owned(),
    })
}

fn build_cors_layer(cors_origins: &[String]) -> Option<CorsLayer> {
    let origins: Vec<&str> = cors_origins
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if origins.is_empty() || origins.iter().all(|o| o.eq_ignore_ascii_case("none")) {
        return None;
    }

    let base = CorsLayer::new()
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers(AllowHeaders::mirror_request())
        .expose_headers([
            HeaderName::from_static("mcp-session-id"),
            HeaderName::from_static("mcp-protocol-version"),
            HeaderName::from_static("x-cast-max-cols"),
            HeaderName::from_static("x-cast-max-rows"),
            header::CONTENT_DISPOSITION,
            header::WWW_AUTHENTICATE,
        ])
        .allow_private_network(true)
        .max_age(Duration::from_secs(600));

    if origins.contains(&"*") {
        return Some(base.allow_origin(Any));
    }

    let parsed: Vec<HeaderValue> = origins
        .into_iter()
        .filter_map(|origin| match HeaderValue::from_str(origin) {
            Ok(val) => Some(val),
            Err(err) => {
                tracing::warn!(origin, error = %err, "ignoring invalid CORS origin");
                None
            }
        })
        .collect();
    if parsed.is_empty() {
        return None;
    }
    Some(base.allow_origin(parsed))
}

#[derive(Debug, Deserialize)]
pub struct PageQuery {
    after: Option<SessionId>,
    limit: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct Page {
    items: Vec<SessionSummary>,
    next_cursor: Option<SessionId>,
}

async fn list_sessions(State(s): State<AppState>, Query(q): Query<PageQuery>) -> Json<Page> {
    let limit = q.limit.unwrap_or(50).clamp(1, crate::registry::MAX_PAGE);
    let entries = s.sessions.registry.page(q.after.as_ref(), limit);
    let items: Vec<SessionSummary> = entries.iter().map(|e| e.summary()).collect();
    let next_cursor = (items.len() == limit)
        .then(|| items.last().map(|e| e.session_id.clone()))
        .flatten();
    Json(Page { items, next_cursor })
}

async fn get_session(State(s): State<AppState>, Path(raw_id): Path<String>) -> Response {
    let Ok(id) = SessionId::parse(&raw_id) else {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    };
    match s.sessions.lookup(&id) {
        Ok(entry) => Json(entry.summary()).into_response(),
        Err(e) => map_http_err(&e),
    }
}

async fn create_session(
    State(s): State<AppState>,
    Json(input): Json<CreateSessionInput>,
) -> Response {
    match s.sessions.create_session(input).await {
        Ok(res) => (StatusCode::CREATED, Json(res)).into_response(),
        Err(e) => map_http_err(&e),
    }
}

async fn delete_session(State(s): State<AppState>, Path(raw_id): Path<String>) -> Response {
    let Ok(id) = SessionId::parse(&raw_id) else {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    };
    match s.sessions.close_session(&id).await {
        Ok(res) => (StatusCode::OK, Json(res)).into_response(),
        Err(e) => map_http_err(&e),
    }
}

async fn get_network_settings(State(s): State<AppState>) -> Response {
    Json(s.sessions.network_defaults_view()).into_response()
}

async fn put_network_settings(
    State(s): State<AppState>,
    Json(input): Json<UpdateNetworkDefaultsInput>,
) -> Response {
    match s.sessions.update_network_defaults(&input) {
        Ok(view) => Json(view).into_response(),
        Err(e) => map_http_err(&e),
    }
}

async fn get_environment_settings(State(s): State<AppState>) -> Response {
    Json(s.sessions.environment_defaults_view()).into_response()
}

async fn put_environment_settings(
    State(s): State<AppState>,
    Json(input): Json<UpdateEnvironmentDefaultsInput>,
) -> Response {
    match s.sessions.update_environment_defaults(&input).await {
        Ok(view) => Json(view).into_response(),
        Err(e) => map_http_err(&e),
    }
}

async fn get_session_network(State(s): State<AppState>, Path(raw_id): Path<String>) -> Response {
    let Ok(id) = SessionId::parse(&raw_id) else {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    };
    match s.sessions.get_session_network(&id) {
        Ok(view) => Json(view).into_response(),
        Err(e) => map_http_err(&e),
    }
}

async fn patch_session_network(
    State(s): State<AppState>,
    Path(raw_id): Path<String>,
    Json(input): Json<UpdateSessionNetworkInput>,
) -> Response {
    let Ok(id) = SessionId::parse(&raw_id) else {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    };
    match s.sessions.update_session_network(&id, &input).await {
        Ok(view) => Json(view).into_response(),
        Err(e) => map_http_err(&e),
    }
}

#[derive(Debug, Deserialize)]
pub struct RecordingPageQuery {
    before: Option<SessionId>,
    limit: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct RecordingPage {
    items: Vec<RecordingSummary>,
    next_cursor: Option<SessionId>,
}

async fn list_recordings(
    State(s): State<AppState>,
    Query(q): Query<RecordingPageQuery>,
) -> Response {
    let limit = q.limit.unwrap_or(50).clamp(1, crate::registry::MAX_PAGE);
    match s.sessions.list_recordings(q.before.as_ref(), limit).await {
        Ok(items) => {
            let next_cursor = (items.len() == limit)
                .then(|| items.last().map(|e| e.session_id.clone()))
                .flatten();
            Json(RecordingPage { items, next_cursor }).into_response()
        }
        Err(e) => map_http_err(&e),
    }
}

async fn get_recording(State(s): State<AppState>, Path(raw_id): Path<String>) -> Response {
    let Ok(id) = SessionId::parse(&raw_id) else {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    };
    match s.sessions.get_recording(&id).await {
        Ok((summary, _)) => Json(summary).into_response(),
        Err(e) => map_http_err(&e),
    }
}

async fn get_recording_cast(State(s): State<AppState>, Path(raw_id): Path<String>) -> Response {
    let Ok(id) = SessionId::parse(&raw_id) else {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    };
    let (summary, path) = match s.sessions.get_recording(&id).await {
        Ok(v) => v,
        Err(e) => return map_http_err(&e),
    };
    s.sessions.flush_recording_if_active(&id).await;
    let file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return map_http_err(&GatewayError::NotFound);
        }
        Err(e) => {
            return map_http_err(&GatewayError::Internal(format!("open cast: {e}")));
        }
    };
    let stream = tokio_util::io::ReaderStream::new(file);
    let body = Body::from_stream(stream);
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            "application/x-asciicast; charset=utf-8",
        )
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-cast-max-cols", summary.max_cols.to_string())
        .header("x-cast-max-rows", summary.max_rows.to_string());
    if let Ok(disp) = HeaderValue::from_str(&format!(
        "inline; filename=\"zelcage-{}.cast\"",
        id.as_str()
    )) {
        builder = builder.header(header::CONTENT_DISPOSITION, disp);
    }
    builder
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn export_recording_gif(
    State(s): State<AppState>,
    Path(raw_id): Path<String>,
    body: Option<Json<GifExportRequest>>,
) -> Response {
    let Ok(id) = SessionId::parse(&raw_id) else {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    };
    let req = body.map_or_else(GifExportRequest::default, |Json(r)| r);
    match s.sessions.export_recording_gif(&id, req).await {
        Ok(gif) => {
            let mut builder = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "image/gif")
                .header(header::CACHE_CONTROL, "no-store")
                .header("x-cast-max-cols", gif.max_cols.to_string())
                .header("x-cast-max-rows", gif.max_rows.to_string());
            if let Ok(disp) = HeaderValue::from_str(&format!(
                "attachment; filename=\"zelcage-{}.gif\"",
                id.as_str()
            )) {
                builder = builder.header(header::CONTENT_DISPOSITION, disp);
            }
            builder
                .body(Body::from(gif.bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(e) => map_http_err(&e),
    }
}

async fn delete_recording(State(s): State<AppState>, Path(raw_id): Path<String>) -> Response {
    let Ok(id) = SessionId::parse(&raw_id) else {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    };
    match s.sessions.delete_recording(&id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => map_http_err(&e),
    }
}

#[derive(Debug, Serialize)]
struct ErrBody {
    error: String,
}

#[derive(Debug, Deserialize)]
struct WorkspacePathQuery {
    #[serde(default)]
    path: String,
}

fn all_active_session_workspaces(s: &AppState) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor: Option<SessionId> = None;
    loop {
        let page = s
            .sessions
            .registry
            .page(cursor.as_ref(), crate::registry::MAX_PAGE);
        let count = page.len();
        for entry in &page {
            out.push(entry.summary().workspace);
        }
        if count < crate::registry::MAX_PAGE {
            break;
        }
        cursor = page.last().map(|e| e.summary().session_id);
        if cursor.is_none() {
            break;
        }
    }
    out
}

async fn list_workspaces_handler(State(s): State<AppState>) -> Response {
    let ws_root = s.sessions.runner.config().workspace_root.clone();
    let shared_dir = s.sessions.env_config_snapshot().shared_dir;
    let active_raw = all_active_session_workspaces(&s);
    let mut active_counts = std::collections::BTreeMap::new();
    for raw in active_raw {
        if let Ok(canon) = tokio::fs::canonicalize(&raw).await {
            *active_counts.entry(canon).or_insert(0) += 1;
        }
    }
    match crate::workspace::list_workspaces(ws_root, active_counts, shared_dir).await {
        Ok(items) => Json(items).into_response(),
        Err(e) => map_http_err(&e),
    }
}

async fn workspace_tree_handler(
    State(s): State<AppState>,
    Path(name): Path<String>,
    Query(q): Query<WorkspacePathQuery>,
) -> Response {
    let ws_root = s.sessions.runner.config().workspace_root.clone();
    match crate::workspace::list_workspace_tree(ws_root, name, q.path).await {
        Ok(tree) => Json(tree).into_response(),
        Err(e) => map_http_err(&e),
    }
}

async fn workspace_file_handler(
    State(s): State<AppState>,
    Path(name): Path<String>,
    Query(q): Query<WorkspacePathQuery>,
) -> Response {
    let ws_root = s.sessions.runner.config().workspace_root.clone();
    match crate::workspace::preview_workspace_file(ws_root, name, q.path).await {
        Ok(preview) => Json(preview).into_response(),
        Err(e) => map_http_err(&e),
    }
}

async fn workspace_download_handler(
    State(s): State<AppState>,
    Path(name): Path<String>,
    Query(q): Query<WorkspacePathQuery>,
) -> Response {
    let ws_root = s.sessions.runner.config().workspace_root.clone();
    match crate::workspace::open_workspace_download(ws_root, name, q.path).await {
        Ok((file, filename)) => {
            let safe_name: String = filename
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let stream = tokio_util::io::ReaderStream::new(file);
            let mut resp = Response::new(Body::from_stream(stream));
            let headers = resp.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            if let Ok(val) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\""))
            {
                headers.insert(header::CONTENT_DISPOSITION, val);
            }
            resp
        }
        Err(e) => map_http_err(&e),
    }
}

async fn delete_workspace_handler(State(s): State<AppState>, Path(name): Path<String>) -> Response {
    let ws_root = s.sessions.runner.config().workspace_root.clone();
    let env_cfg = s.sessions.env_config_snapshot();
    let active_raw = all_active_session_workspaces(&s);
    let mut active_paths = Vec::with_capacity(active_raw.len() + 1);
    for raw in active_raw {
        if let Ok(canon) = tokio::fs::canonicalize(&raw).await {
            active_paths.push(canon);
        }
    }
    // Protect the configured shared directory while enabled or while any session is active.
    if (env_cfg.shared_dir_enabled || !active_paths.is_empty())
        && let Ok(shared_canon) = tokio::fs::canonicalize(&env_cfg.shared_dir).await
    {
        active_paths.push(shared_canon);
    }
    match crate::workspace::delete_workspace(ws_root, name, active_paths).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => map_http_err(&e),
    }
}

fn map_http_err(e: &GatewayError) -> Response {
    let status = match e {
        GatewayError::BadRequest(_) => StatusCode::BAD_REQUEST,
        GatewayError::NotFound | GatewayError::PaneNotFound(_) => StatusCode::NOT_FOUND,
        GatewayError::Closing | GatewayError::Conflict(_) => StatusCode::CONFLICT,
        GatewayError::NotImplemented(_) => StatusCode::NOT_IMPLEMENTED,
        GatewayError::Timeout => StatusCode::GATEWAY_TIMEOUT,
        GatewayError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(ErrBody {
            error: e.to_string(),
        }),
    )
        .into_response()
}
