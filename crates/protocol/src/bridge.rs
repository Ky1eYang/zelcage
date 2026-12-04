//! Wire protocol between the gateway and `zellij-bridge-plugin` over `zellij pipe`.
//!
//! The gateway runs
//! `zellij pipe --plugin <url> --name <op> -- <json request>`
//! and the plugin replies with exactly one JSON [`BridgeResponse`] via
//! `cli_pipe_output` followed by `unblock_cli_pipe_input`.

use serde::{Deserialize, Serialize};

use crate::{Cursor, PaneId, Topology};

/// Pipe names understood by the plugin.
pub mod op {
    pub const PING: &str = "zelcage.ping";
    pub const TOPOLOGY: &str = "zelcage.topology";
    pub const WRITE: &str = "zelcage.write";
    pub const SCROLLBACK: &str = "zelcage.scrollback";
}

/// Upper bound on lines returned by [`op::SCROLLBACK`] (mirrors the snapshot tool limit).
pub const MAX_SCROLLBACK_LINES: u32 = crate::tools::MAX_SNAPSHOT_LINES;

/// Payload of [`op::SCROLLBACK`]: read-only, focus-free pane contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrollbackRequest {
    pub pane_id: PaneId,
    /// Include lines above the viewport (bounded by `max_lines`).
    #[serde(default)]
    pub full: bool,
    /// Keep at most this many trailing lines of `above` (clamped to [`MAX_SCROLLBACK_LINES`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lines: Option<u32>,
}

/// Upper bound for a single write payload (bytes), keeps per-request cost O(1).
pub const MAX_WRITE_BYTES: usize = 64 * 1024;

/// Payload of [`op::WRITE`]. Exactly one of `text` / `bytes` should be set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteRequest {
    pub pane_id: PaneId,
    /// UTF-8 text written verbatim (no implicit newline).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Raw bytes (for control sequences that are not valid UTF-8 text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<Vec<u8>>,
}

impl WriteRequest {
    pub fn len(&self) -> usize {
        self.text.as_ref().map_or(0, String::len) + self.bytes.as_ref().map_or(0, Vec::len)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BridgeData {
    Pong {
        plugin_version: String,
    },
    Topology(Topology),
    Written {
        pane_id: PaneId,
        bytes: usize,
    },
    Scrollback {
        pane_id: PaneId,
        cols: u16,
        rows: u16,
        /// Lines above the viewport (oldest first, truncated to `max_lines`).
        above: Vec<String>,
        viewport: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<Cursor>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BridgeResponse {
    Ok {
        data: BridgeData,
    },
    Error {
        code: BridgeErrorCode,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeErrorCode {
    BadRequest,
    UnknownOp,
    PaneNotFound,
    PermissionDenied,
    PayloadTooLarge,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_wire_format_is_stable() {
        let r = BridgeResponse::Ok {
            data: BridgeData::Written {
                pane_id: PaneId(3),
                bytes: 5,
            },
        };
        let s = serde_json::to_string(&r).unwrap();
        assert_eq!(
            s,
            r#"{"status":"ok","data":{"kind":"written","pane_id":3,"bytes":5}}"#
        );
        assert_eq!(serde_json::from_str::<BridgeResponse>(&s).unwrap(), r);
    }
}
