//! WebSocket PTY bridge (`/ws/session/:id`).
//!
//! Reads from `AnchorClient::subscribe()` (fixed-capacity broadcast ring) and
//! forwards raw PTY bytes as binary WS frames. Slow consumers observe `Lagged`
//! and trigger a full redraw (`SIGWINCH`) instead of back-pressuring the PTY.

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use protocol::SessionId;
use sandbox_runner::TermSize;
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;
use tracing::debug;

use crate::routes::AppState;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsControl {
    Resize { cols: u16, rows: u16 },
    Redraw,
}

pub async fn ws_handler(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    let Ok(session_id) = SessionId::parse(&raw_id) else {
        return (StatusCode::BAD_REQUEST, "invalid session id").into_response();
    };
    let Some(entry) = state.sessions.registry.get(&session_id) else {
        return (StatusCode::NOT_FOUND, "session not found").into_response();
    };
    let Some(rt) = &entry.runtime else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "session runtime missing").into_response();
    };
    let anchor = std::sync::Arc::clone(&rt.anchor);
    let shutdown = state.sessions.shutdown.clone();

    ws.protocols(["zelcage.v1"])
        .on_upgrade(move |socket| serve_socket(socket, session_id, anchor, shutdown))
}

async fn serve_socket(
    socket: WebSocket,
    session_id: SessionId,
    anchor: std::sync::Arc<sandbox_runner::AnchorClient>,
    shutdown: tokio_util::sync::CancellationToken,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut pty_rx = anchor.subscribe();
    let mut exited = anchor.exited();

    // Promptly paint the current terminal state for newly connected viewers.
    anchor.trigger_redraw();

    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            changed = exited.changed() => {
                if changed.is_err() || *exited.borrow() {
                    break;
                }
            }
            chunk = pty_rx.recv() => {
                match chunk {
                    Ok(bytes) => {
                        if ws_tx.send(Message::Binary(bytes.to_vec().into())).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        debug!(%session_id, skipped, "ws client lagged; triggering redraw");
                        anchor.trigger_redraw();
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            msg = ws_rx.next() => {
                match msg {
                    Some(Ok(Message::Binary(b))) => {
                        let _ = anchor.try_input(&b);
                    }
                    Some(Ok(Message::Text(t))) => {
                        if let Ok(ctrl) = serde_json::from_str::<WsControl>(&t) {
                            match ctrl {
                                WsControl::Resize { cols, rows } => {
                                    if (40..=300).contains(&cols) && (12..=120).contains(&rows) {
                                        let _ = anchor.resize(TermSize { cols, rows });
                                    }
                                }
                                WsControl::Redraw => anchor.trigger_redraw(),
                            }
                        } else {
                            let _ = anchor.try_input(t.as_bytes());
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        if ws_tx.send(Message::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    Some(Ok(Message::Pong(_))) => {}
                }
            }
        }
    }
    let _ = ws_tx.close().await;
}
