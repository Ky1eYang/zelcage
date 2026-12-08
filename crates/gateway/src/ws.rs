//! WebSocket PTY bridge (`/ws/session/:id`).
//!
//! Reads from `AnchorClient::subscribe()` (fixed-capacity broadcast ring) and
//! forwards raw PTY bytes as binary WS frames. Slow consumers observe `Lagged`
//! and trigger a full redraw (`SIGWINCH`) instead of back-pressuring the PTY.

use std::pin::Pin;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use protocol::SessionId;
use sandbox_runner::TermSize;
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Sleep;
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

/// Terminal mode initialization sequence replayed to newly attached WebSocket
/// viewers: alternate screen (`?1049h`), normal + button-event + SGR mouse
/// reporting (`?1000h`, `?1002h`, `?1006h`), and bracketed paste (`?2004h`).
/// Zellij emits these once when the anchor PTY attaches, not on `SIGWINCH`.
const VIEWER_INIT_MODES: &[u8] = b"\x1b[?1049h\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[?2004h";
const REPAINT_NUDGE_DELAY: Duration = Duration::from_millis(30);

/// Nudges PTY width by 1 col and returns a timer to restore `target` so
/// `zellij attach` always observes a real dimension change and repaints the
/// full viewport (Zellij skips repainting on same-size `SIGWINCH`).
fn schedule_force_repaint(
    anchor: &sandbox_runner::AnchorClient,
    target: TermSize,
) -> (Pin<Box<Sleep>>, TermSize) {
    let nudged = TermSize {
        cols: if target.cols > 40 {
            target.cols - 1
        } else {
            target.cols + 1
        },
        rows: target.rows,
    };
    let _ = anchor.resize_ephemeral(nudged);
    (Box::pin(tokio::time::sleep(REPAINT_NUDGE_DELAY)), target)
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

    // Enable mouse reporting & alternate screen before asking Zellij to repaint.
    if ws_tx
        .send(Message::Binary(VIEWER_INIT_MODES.to_vec().into()))
        .await
        .is_err()
    {
        return;
    }
    let mut pending_restore: Option<(Pin<Box<Sleep>>, TermSize)> =
        Some(schedule_force_repaint(&anchor, anchor.current_size()));

    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            changed = exited.changed() => {
                if changed.is_err() || *exited.borrow() {
                    break;
                }
            }
            () = async {
                if let Some((sleep, _)) = pending_restore.as_mut() {
                    sleep.as_mut().await;
                } else {
                    std::future::pending::<()>().await;
                }
            }, if pending_restore.is_some() => {
                if let Some((_, target)) = pending_restore.take() {
                    let _ = anchor.resize_ephemeral(target);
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
                        pending_restore = Some(schedule_force_repaint(&anchor, anchor.current_size()));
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
                                        let target = TermSize { cols, rows };
                                        if anchor.current_size() == target {
                                            pending_restore = Some(schedule_force_repaint(&anchor, target));
                                        } else {
                                            pending_restore = None;
                                            let _ = anchor.resize(target);
                                        }
                                    }
                                }
                                WsControl::Redraw => {
                                    let target = pending_restore
                                        .as_ref()
                                        .map_or_else(|| anchor.current_size(), |(_, sz)| *sz);
                                    pending_restore = Some(schedule_force_repaint(&anchor, target));
                                }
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
