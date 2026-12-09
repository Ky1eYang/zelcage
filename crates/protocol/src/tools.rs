//! MCP tool input types (v0.2.0). Field names and bounds mirror the protocol JSON Schema.

use serde::{Deserialize, Serialize};

use crate::{PaneId, SandboxPolicy, SessionId, TabId, ValidationError, WaitConfig, check_range};

pub const MAX_SNAPSHOT_LINES: u32 = 2000;
pub const MAX_COMMAND_LEN: usize = 16 * 1024;
pub const MAX_KEYS: usize = 256;
pub const MAX_LAYOUT_LEN: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CreateSessionInput {
    /// Optional human-readable session label (<=128 bytes) shown in the Web Dashboard and session list so human co-viewers can identify this sandbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional read-write workspace directory mounted into the sandbox. Relative paths (recommended, e.g. `"my-app"` or `"team/api"`) resolve under the gateway workspace root (default `~/.zelcage`) and are created automatically if missing. When omitted, a traceable per-session directory under `~/.zelcage/` is auto-created. Absolute paths inside the workspace root or configured `--allowed-root` directories are also accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Initial anchor terminal width in columns (40..=300, default 120). Sets the Zellij session viewport width for the Web Dashboard and all read-only snapshots/screenshots.
    #[serde(default = "d_cols")]
    #[cfg_attr(feature = "schema", schemars(range(min = 40, max = 300)))]
    pub initial_cols: u16,
    /// Initial anchor terminal height in rows (12..=120, default 40). Sets the Zellij session viewport height.
    #[serde(default = "d_rows")]
    #[cfg_attr(feature = "schema", schemars(range(min = 12, max = 120)))]
    pub initial_rows: u16,
    /// Per-session cgroup v2 resource limits and network isolation settings.
    #[serde(default)]
    pub sandbox_policy: SandboxPolicy,
    /// Enable outer-PTY asciicast v2 recording for replay and GIF export (default `true`).
    #[serde(default = "d_true")]
    pub record: bool,
    /// Default terminal character encoding for panes in this session (default `"utf-8"`). Supported values include `"utf-8"`, `"gbk"`, `"gb18030"`, `"big5"`, `"shift_jis"`, `"euc-jp"`, `"euc-kr"`, `"iso-8859-1"`, `"windows-1252"`, and `"koi8-r"`. Inside any pane, set `ZELCAGE_ENCODING=<enc>` to hot-switch in place or run `zc-enc <enc> [cmd...]` for a single command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
}

const fn d_cols() -> u16 {
    120
}
const fn d_rows() -> u16 {
    40
}

impl CreateSessionInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if let Some(w) = &self.workspace
            && (w.len() > 1024 || w.contains('\0'))
        {
            return Err(ValidationError::new(
                "workspace",
                "must be at most 1024 bytes without NUL",
            ));
        }
        if self.name.as_ref().is_some_and(|n| n.len() > 128) {
            return Err(ValidationError::new("name", "at most 128 bytes"));
        }
        check_range("initial_cols", self.initial_cols, 40, 300)?;
        check_range("initial_rows", self.initial_rows, 12, 120)?;
        if let Some(enc) = &self.encoding {
            crate::normalize_encoding_label(enc)?;
        }
        self.sandbox_policy.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionRef {
    /// Target session ID (32-char lowercase hex).
    pub session_id: SessionId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PaneRef {
    /// Target session ID.
    pub session_id: SessionId,
    /// Optional tab ID hint (`pane_id` is globally unique across tabs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<TabId>,
    /// Target terminal pane ID.
    pub pane_id: PaneId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SnapshotInput {
    #[serde(flatten)]
    pub target: PaneRef,
    /// Maximum trailing lines to return from scrollback plus viewport (1..=2000). When omitted, returns only the current visible viewport (trailing blank lines trimmed); when set, includes scrollback history up to this limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 2000)))]
    pub lines: Option<u32>,
    /// When `true`, preserves raw ANSI SGR escape sequences via Zellij screen dump (`cursor` is omitted). When `false` (default), returns stripped plain text with cursor coordinates.
    #[serde(default)]
    pub include_ansi: bool,
}

impl SnapshotInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if let Some(l) = self.lines {
            check_range("lines", l, 1, MAX_SNAPSHOT_LINES)?;
        }
        Ok(())
    }
}

/// Terminal color palette used when rasterizing a screenshot (`dark` or `light`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

/// Raster image encoding for screenshots (`png` lossless or `webp`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ImageFormat {
    #[default]
    Png,
    Webp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ScreenshotInput {
    #[serde(flatten)]
    pub target: PaneRef,
    /// Color theme for rendering the terminal grid: `dark` (default) or `light`.
    #[serde(default)]
    pub theme: Theme,
    /// Output image format: `png` (default, lossless) or `webp`. Returned as structured Base64 data and as an MCP image content block.
    #[serde(default)]
    pub format: ImageFormat,
    /// When `true` (default), attaches a plain-text preview alongside the image in the structured payload for exact character verification without OCR errors.
    #[serde(default = "d_true")]
    pub include_text_preview: bool,
}

const fn d_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SendInputInput {
    #[serde(flatten)]
    pub target: PaneRef,
    /// Raw UTF-8 text written directly to the target pane without appending a newline (max 64 KiB). At least one of `text` or `keys` is required; when both are supplied, `text` is written before `keys`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Ordered list of key names (max 256) encoded to terminal control/escape sequences without moving human focus. Supported names: `Enter`/`Return`/`CR`, `LF`/`Newline`, `Tab`, `Shift+Tab`/`Backtab`, `Esc`/`Escape`, `Backspace`/`BS`, `Space`, `Up`/`Down`/`Left`/`Right`, `Home`/`End`, `Insert`, `Delete`/`Del`, `PageUp`/`PgUp`, `PageDown`/`PgDn`, `F1`..`F12`, `Ctrl+<a-z|@|[|\|]|^|_|?>` (also `Ctrl-<k>` / `C-<k>`), `Alt+<key>`, or single characters. Examples: `["Ctrl+c"]`, `["Up", "Enter"]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    /// Post-input wait strategy (default: `idle`; `regex` checks newly arrived output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<WaitConfig>,
}

impl SendInputInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.text.is_none() && self.keys.is_empty() {
            return Err(ValidationError::new(
                "text",
                "either text or keys is required",
            ));
        }
        if self
            .text
            .as_ref()
            .is_some_and(|t| t.len() > crate::bridge::MAX_WRITE_BYTES)
        {
            return Err(ValidationError::new("text", "too long"));
        }
        if self.keys.len() > MAX_KEYS {
            return Err(ValidationError::new(
                "keys",
                format!("at most {MAX_KEYS} keys"),
            ));
        }
        self.wait.as_ref().map_or(Ok(()), WaitConfig::validate)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RunCommandInput {
    #[serde(flatten)]
    pub target: PaneRef,
    /// Shell command to run visibly in the target pane (1..=16384 bytes). A trailing newline is appended automatically. Prefer clear foreground commands that leave a readable trace for human co-viewers rather than hidden/silent subshells.
    pub command: String,
    /// When `true`, appends a lightweight exit-code marker to populate `exit_code` if the command finishes before `wait` returns (omitted on `mode = "none"` or timeout; default `false`). Only set `true` at an interactive POSIX shell prompt—never inside a TUI, REPL, or nested prompt.
    #[serde(default)]
    pub capture_exit_code: bool,
    /// Post-command wait strategy (default: `idle`; `regex` checks newly arrived output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<WaitConfig>,
}

impl RunCommandInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.command.is_empty() || self.command.len() > MAX_COMMAND_LEN {
            return Err(ValidationError::new(
                "command",
                format!("length must be in [1, {MAX_COMMAND_LEN}]"),
            ));
        }
        self.wait.as_ref().map_or(Ok(()), WaitConfig::validate)
    }
}

/// Low-frequency Zellij layout operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ActionOp {
    NewPane,
    ClosePane,
    NewTab,
    CloseTab,
    RenamePane,
    RenameTab,
}

/// Split direction when `op = "new_pane"`: `right` (side-by-side) or `down` (stacked).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Right,
    Down,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ActionInput {
    /// Target session ID.
    pub session_id: SessionId,
    /// Tab ID: `close_tab`/`rename_tab` required; `new_pane` optional (focused); `new_tab` ignores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<TabId>,
    /// Target pane ID: required for `close_pane` and `rename_pane`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<PaneId>,
    /// Layout operation: `new_pane` (splits without stealing focus via `--no-focus`, returns `pane_id`), `close_pane` (requires `pane_id`), `new_tab` (returns `tab_id`), `close_tab` (requires `tab_id`), `rename_pane` (requires `pane_id` + `name`), `rename_tab` (requires `tab_id` + `name`).
    pub op: ActionOp,
    /// Split direction for `op = "new_pane"`: `right` (side-by-side, vertical split line) or `down` (stacked, horizontal split line). Ignored by other operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<Direction>,
    /// Human-readable title for the pane or tab. Required for `rename_pane` and `rename_tab`; optional initial label for `new_pane` (applied stickily via `rename-pane` so shell prompts do not overwrite it) and `new_tab`. Always pick descriptive names (e.g. `build`, `tests`, `dev-server`) so human co-viewers can follow your work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional tab layout for `op = "new_tab"` (ignored by other ops). Accepts a built-in preset (`single`, `two_col`, `left_right_stack`, `grid_2x2`) or a raw Zellij KDL `layout { ... }` string (<=8192 bytes) to create multi-pane layouts in a single call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
}

impl ActionInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if let Some(l) = &self.layout
            && (l.trim().is_empty() || l.len() > MAX_LAYOUT_LEN || l.contains('\0'))
        {
            return Err(ValidationError::new(
                "layout",
                format!("length must be in [1, {MAX_LAYOUT_LEN}] without NUL"),
            ));
        }
        match self.op {
            ActionOp::ClosePane | ActionOp::RenamePane if self.pane_id.is_none() => {
                Err(ValidationError::new("pane_id", "required for this op"))
            }
            ActionOp::CloseTab | ActionOp::RenameTab if self.tab_id.is_none() => {
                Err(ValidationError::new("tab_id", "required for this op"))
            }
            ActionOp::RenamePane | ActionOp::RenameTab if self.name.is_none() => {
                Err(ValidationError::new("name", "required for rename ops"))
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WaitForInput {
    #[serde(flatten)]
    pub target: PaneRef,
    /// Wait strategy (`regex` checks current frame plus newly arrived output).
    pub wait: WaitConfig,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_session_defaults() {
        let i: CreateSessionInput = serde_json::from_str(r#"{"workspace":"my-app"}"#).unwrap();
        assert_eq!(i.workspace.as_deref(), Some("my-app"));
        assert_eq!((i.initial_cols, i.initial_rows), (120, 40));
        assert!(i.sandbox_policy.network_enabled);
        i.validate().unwrap();

        let offline: CreateSessionInput =
            serde_json::from_str(r#"{"sandbox_policy":{"network_enabled":false}}"#).unwrap();
        assert!(!offline.sandbox_policy.network_enabled);
        offline.validate().unwrap();
    }

    #[test]
    fn create_session_allows_omitted_workspace() {
        let i: CreateSessionInput = serde_json::from_str(r"{}").unwrap();
        assert_eq!(i.workspace, None);
        assert_eq!((i.initial_cols, i.initial_rows), (120, 40));
        i.validate().unwrap();
    }

    #[test]
    fn pane_ref_flattened() {
        let i: SnapshotInput = serde_json::from_str(
            r#"{"session_id":"0193a1b2c3d47e8f9a0b1c2d3e4f5a6b","pane_id":1,"lines":10}"#,
        )
        .unwrap();
        assert_eq!(i.target.pane_id, PaneId(1));
        i.validate().unwrap();
    }
}
