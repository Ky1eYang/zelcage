//! HTTP & WebSocket routing.

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{any_service, get};
use axum::{Json, Router, middleware};
use protocol::SessionId;
use protocol::tools::CreateSessionInput;
use serde::{Deserialize, Serialize};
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
    pub token: BearerToken,
}

pub fn router(
    sessions: &Arc<SessionManager>,
    token: BearerToken,
    mcp_auth: McpAuth,
    web_dir: Option<PathBuf>,
) -> Router {
    let state = AppState {
        sessions: Arc::clone(sessions),
        token: token.clone(),
    };

    let api = Router::new()
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route(
            "/api/sessions/{id}",
            get(get_session).delete(delete_session),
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
        .merge(oauth_routes)
        .merge(api)
        .merge(ws_routes)
        .merge(mcp_routes);

    if let Some(dir) = web_dir {
        let index = dir.join("index.html");
        app = app.fallback_service(ServeDir::new(dir).fallback(ServeFile::new(index)));
    }
    app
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

#[derive(Debug, Serialize)]
struct ErrBody {
    error: String,
}

fn map_http_err(e: &GatewayError) -> Response {
    let status = match e {
        GatewayError::BadRequest(_) => StatusCode::BAD_REQUEST,
        GatewayError::NotFound | GatewayError::PaneNotFound(_) => StatusCode::NOT_FOUND,
        GatewayError::Closing => StatusCode::CONFLICT,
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
