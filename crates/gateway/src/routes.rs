//! HTTP routing.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router, middleware};
use protocol::SessionId;
use serde::{Deserialize, Serialize};

use crate::auth::{BearerToken, require_bearer};
use crate::registry::{Registry, SessionEntry};

#[derive(Debug, Clone)]
pub struct AppState {
    pub registry: Arc<Registry>,
}

pub fn router(state: AppState, token: BearerToken) -> Router {
    let api = Router::new()
        .route("/api/sessions", get(list_sessions).post(not_implemented))
        .route("/api/sessions/{id}", axum::routing::delete(not_implemented))
        .route("/ws/session/{id}", get(not_implemented))
        .route("/mcp", axum::routing::any(not_implemented))
        .layer(middleware::from_fn_with_state(token, require_bearer))
        .with_state(state);
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .merge(api)
}

#[derive(Debug, Deserialize)]
pub struct PageQuery {
    after: Option<SessionId>,
    limit: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct Page {
    items: Vec<Arc<SessionEntry>>,
    next_cursor: Option<SessionId>,
}

async fn list_sessions(State(s): State<AppState>, Query(q): Query<PageQuery>) -> Json<Page> {
    let limit = q.limit.unwrap_or(50);
    let items = s.registry.page(q.after.as_ref(), limit);
    let next_cursor = (items.len() == limit.clamp(1, crate::registry::MAX_PAGE))
        .then(|| items.last().map(|e| e.session_id.clone()))
        .flatten();
    Json(Page { items, next_cursor })
}

async fn not_implemented() -> impl IntoResponse {
    (
        StatusCode::NOT_IMPLEMENTED,
        "not implemented yet (v0.1 Phase 3)",
    )
}
