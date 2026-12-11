//! Workspace directory inspection and lifecycle DTOs (pure data, no IO).

use serde::{Deserialize, Serialize};

/// Lifecycle status of a directory under `workspace_root`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceStatus {
    /// Mounted by one or more currently active (`Running` / `Starting`) sessions.
    Running,
    /// Configured shared read-write output directory (`/shared`).
    Shared,
    /// Retained on disk with no active session (safe to inspect or delete).
    Idle,
}

/// Summary of a single top-level directory under `workspace_root` (excluding `recordings/`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkspaceSummary {
    /// Directory basename under `workspace_root`.
    pub name: String,
    /// Canonical host path.
    pub path: String,
    pub status: WorkspaceStatus,
    /// Number of currently active sessions mounting this directory.
    pub active_sessions: usize,
    /// Bounded approximate size in bytes (walking up to a hard entry cap).
    pub size_bytes: u64,
    /// `true` when size estimation hit the entry-count cap (e.g. huge `node_modules`).
    pub size_truncated: bool,
    /// Approximate entry count scanned.
    pub entry_count: u64,
    /// Last modification timestamp (Unix ms).
    pub modified_at_ms: i64,
}

/// Single entry returned by `GET /api/workspaces/{name}/tree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkspaceEntry {
    pub name: String,
    /// Relative POSIX path inside the workspace.
    pub rel_path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size_bytes: u64,
    pub modified_at_ms: i64,
}

/// Response returned by `GET /api/workspaces/{name}/tree?path=...`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkspaceTreeResponse {
    pub workspace: String,
    pub rel_path: String,
    pub entries: Vec<WorkspaceEntry>,
    /// `true` if the directory had more than the per-directory listing cap (200 entries).
    pub truncated: bool,
}

/// Response returned by `GET /api/workspaces/{name}/file?path=...`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkspaceFilePreview {
    pub workspace: String,
    pub rel_path: String,
    pub size_bytes: u64,
    pub is_binary: bool,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}
