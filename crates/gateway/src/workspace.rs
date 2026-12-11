//! Safe, bounded inspection, streaming download, and explicit deletion of
//! session workspace directories under `RunnerConfig::workspace_root`.
//!
//! Security & Complexity (`AGENTS.md` §2 & §3):
//! - Strictly confined to direct subdirectories of `workspace_root` (excluding `recordings/`).
//! - Rejects symlinks escaping `workspace_root` or the target workspace.
//! - Directory size estimation is capped at `MAX_SIZE_WALK_ENTRIES` entries per workspace
//!   and never follows symlinks; directory listing is capped at `MAX_TREE_ENTRIES` (200).
//! - All blocking filesystem traversal runs inside `tokio::task::spawn_blocking`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use protocol::{
    WorkspaceEntry, WorkspaceFilePreview, WorkspaceStatus, WorkspaceSummary, WorkspaceTreeResponse,
};

use crate::session::GatewayError;

const MAX_WORKSPACES: usize = 200;
const MAX_SIZE_WALK_ENTRIES: u64 = 2_000;
const MAX_TREE_ENTRIES: usize = 200;
const MAX_PREVIEW_BYTES: usize = 256 * 1024;
const RESERVED_DIR: &str = "recordings";

/// Validates a single top-level workspace directory name (no slashes, traversal, or `recordings`).
pub fn validate_workspace_name(name: &str) -> Result<&str, GatewayError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed == RESERVED_DIR
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return Err(GatewayError::BadRequest(format!(
            "invalid workspace name `{name}`"
        )));
    }
    Ok(trimmed)
}

/// Validates and joins a relative path inside a workspace, rejecting traversal and escaping symlinks.
fn resolve_inside_workspace(
    ws_canon: &Path,
    raw_rel: &str,
) -> Result<(PathBuf, String), GatewayError> {
    let trimmed = raw_rel.trim().trim_start_matches('/');
    if trimmed.is_empty() {
        return Ok((ws_canon.to_path_buf(), String::new()));
    }
    if trimmed.contains('\0') || trimmed.contains('\\') {
        return Err(GatewayError::BadRequest("invalid relative path".into()));
    }
    let mut joined = ws_canon.to_path_buf();
    let mut clean_parts: Vec<&str> = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg
                    .to_str()
                    .ok_or_else(|| GatewayError::BadRequest("non-UTF-8 path segment".into()))?;
                joined.push(s);
                clean_parts.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(GatewayError::BadRequest(
                    "path traversal is not allowed".into(),
                ));
            }
        }
    }
    let target_canon = fs::canonicalize(&joined).map_err(|_| GatewayError::NotFound)?;
    if !target_canon.starts_with(ws_canon) {
        return Err(GatewayError::BadRequest(
            "path escapes workspace boundary".into(),
        ));
    }
    Ok((target_canon, clean_parts.join("/")))
}

fn resolve_workspace_dir(workspace_root: &Path, name: &str) -> Result<PathBuf, GatewayError> {
    let valid = validate_workspace_name(name)?;
    let root_canon = fs::canonicalize(workspace_root)
        .map_err(|e| GatewayError::Internal(format!("workspace root: {e}")))?;
    let candidate = root_canon.join(valid);
    let sym_meta = fs::symlink_metadata(&candidate).map_err(|_| GatewayError::NotFound)?;
    if sym_meta.file_type().is_symlink() || !sym_meta.is_dir() {
        return Err(GatewayError::BadRequest(
            "target is not a regular workspace directory".into(),
        ));
    }
    let canon = fs::canonicalize(&candidate).map_err(|_| GatewayError::NotFound)?;
    if !canon.starts_with(&root_canon) || canon == root_canon {
        return Err(GatewayError::BadRequest(
            "workspace escapes workspace root".into(),
        ));
    }
    Ok(canon)
}

fn mtime_ms(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Bounded iterative directory size estimator (never follows symlinks).
fn bounded_dir_size(root: &Path) -> (u64, u64, bool) {
    let mut stack = vec![root.to_path_buf()];
    let mut total_bytes = 0u64;
    let mut entries = 0u64;
    let mut truncated = false;

    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for item in rd.flatten() {
            entries = entries.saturating_add(1);
            if entries > MAX_SIZE_WALK_ENTRIES {
                truncated = true;
                return (total_bytes, MAX_SIZE_WALK_ENTRIES, truncated);
            }
            let Ok(meta) = fs::symlink_metadata(item.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(item.path());
            } else if meta.is_file() {
                total_bytes = total_bytes.saturating_add(meta.len());
            }
        }
    }
    (total_bytes, entries, truncated)
}

/// Lists direct subdirectories of `workspace_root` (excluding `recordings/`).
pub async fn list_workspaces(
    workspace_root: PathBuf,
    active_counts_by_path: BTreeMap<PathBuf, usize>,
    shared_dir: PathBuf,
) -> Result<Vec<WorkspaceSummary>, GatewayError> {
    tokio::task::spawn_blocking(move || {
        let Ok(root_canon) = fs::canonicalize(&workspace_root) else {
            return Ok(Vec::new());
        };
        let shared_canon = fs::canonicalize(&shared_dir).unwrap_or(shared_dir);
        let rd = fs::read_dir(&root_canon)
            .map_err(|e| GatewayError::Internal(format!("read workspace root: {e}")))?;

        let mut items = Vec::new();
        for entry in rd.flatten() {
            if items.len() >= MAX_WORKSPACES {
                break;
            }
            let Some(name_str) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name_str == RESERVED_DIR || name_str.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            let Ok(canon) = fs::canonicalize(&path) else {
                continue;
            };
            let active_sessions = active_counts_by_path.get(&canon).copied().unwrap_or(0);
            let status = if canon == shared_canon {
                WorkspaceStatus::Shared
            } else if active_sessions > 0 {
                WorkspaceStatus::Running
            } else {
                WorkspaceStatus::Idle
            };
            let (size_bytes, entry_count, size_truncated) = bounded_dir_size(&canon);
            items.push(WorkspaceSummary {
                name: name_str,
                path: canon.to_string_lossy().into_owned(),
                status,
                active_sessions,
                size_bytes,
                size_truncated,
                entry_count,
                modified_at_ms: mtime_ms(&meta),
            });
        }

        // Sort: Shared first, then Running, then most recently modified Idle dirs.
        items.sort_by(|a, b| {
            let rank = |s: WorkspaceStatus| match s {
                WorkspaceStatus::Shared => 0u8,
                WorkspaceStatus::Running => 1u8,
                WorkspaceStatus::Idle => 2u8,
            };
            rank(a.status)
                .cmp(&rank(b.status))
                .then_with(|| b.modified_at_ms.cmp(&a.modified_at_ms))
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(items)
    })
    .await
    .map_err(|e| GatewayError::Internal(format!("list workspaces join: {e}")))?
}

/// Lists a single directory level inside `workspace_root/<name>/<rel_path>` (capped at 200 entries).
pub async fn list_workspace_tree(
    workspace_root: PathBuf,
    name: String,
    rel_path: String,
) -> Result<WorkspaceTreeResponse, GatewayError> {
    tokio::task::spawn_blocking(move || {
        let ws_canon = resolve_workspace_dir(&workspace_root, &name)?;
        let (target_dir, clean_rel) = resolve_inside_workspace(&ws_canon, &rel_path)?;
        let meta = fs::metadata(&target_dir).map_err(|_| GatewayError::NotFound)?;
        if !meta.is_dir() {
            return Err(GatewayError::BadRequest("path is not a directory".into()));
        }

        let rd = fs::read_dir(&target_dir)
            .map_err(|e| GatewayError::Internal(format!("read dir: {e}")))?;
        let mut entries = Vec::new();
        let mut truncated = false;
        for item in rd.flatten() {
            let Some(entry_name) = item.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Ok(sym) = fs::symlink_metadata(item.path()) else {
                continue;
            };
            let is_symlink = sym.file_type().is_symlink();
            let is_dir = if is_symlink {
                fs::canonicalize(item.path())
                    .ok()
                    .filter(|p| p.starts_with(&ws_canon))
                    .and_then(|p| fs::metadata(p).ok())
                    .is_some_and(|m| m.is_dir())
            } else {
                sym.is_dir()
            };
            let entry_rel = if clean_rel.is_empty() {
                entry_name.clone()
            } else {
                format!("{clean_rel}/{entry_name}")
            };
            entries.push(WorkspaceEntry {
                name: entry_name,
                rel_path: entry_rel,
                is_dir,
                is_symlink,
                size_bytes: if is_dir { 0 } else { sym.len() },
                modified_at_ms: mtime_ms(&sym),
            });
            if entries.len() > MAX_TREE_ENTRIES {
                truncated = true;
                entries.truncate(MAX_TREE_ENTRIES);
                break;
            }
        }
        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
        Ok(WorkspaceTreeResponse {
            workspace: name,
            rel_path: clean_rel,
            entries,
            truncated,
        })
    })
    .await
    .map_err(|e| GatewayError::Internal(format!("tree join: {e}")))?
}

/// Reads a bounded UTF-8 text preview (up to 256 KiB) of a file inside `workspace_root/<name>`.
pub async fn preview_workspace_file(
    workspace_root: PathBuf,
    name: String,
    rel_path: String,
) -> Result<WorkspaceFilePreview, GatewayError> {
    tokio::task::spawn_blocking(move || {
        let ws_canon = resolve_workspace_dir(&workspace_root, &name)?;
        let (target_file, clean_rel) = resolve_inside_workspace(&ws_canon, &rel_path)?;
        if clean_rel.is_empty() {
            return Err(GatewayError::BadRequest("file path is required".into()));
        }
        let meta = fs::metadata(&target_file).map_err(|_| GatewayError::NotFound)?;
        if !meta.is_file() {
            return Err(GatewayError::BadRequest(
                "target is not a regular file".into(),
            ));
        }
        let size_bytes = meta.len();
        let file = fs::File::open(&target_file).map_err(|_| GatewayError::NotFound)?;
        let mut buf = Vec::with_capacity(
            usize::try_from(size_bytes)
                .unwrap_or(MAX_PREVIEW_BYTES)
                .min(MAX_PREVIEW_BYTES),
        );
        file.take(MAX_PREVIEW_BYTES as u64)
            .read_to_end(&mut buf)
            .map_err(|e| GatewayError::Internal(format!("read preview: {e}")))?;

        let truncated = size_bytes > u64::try_from(buf.len()).unwrap_or(u64::MAX);
        if buf.contains(&0) {
            return Ok(WorkspaceFilePreview {
                workspace: name,
                rel_path: clean_rel,
                size_bytes,
                is_binary: true,
                truncated,
                content: None,
            });
        }
        match String::from_utf8(buf) {
            Ok(text) => Ok(WorkspaceFilePreview {
                workspace: name,
                rel_path: clean_rel,
                size_bytes,
                is_binary: false,
                truncated,
                content: Some(text),
            }),
            Err(err) if truncated && err.utf8_error().error_len().is_none() => {
                let valid = err.utf8_error().valid_up_to();
                let mut bytes = err.into_bytes();
                bytes.truncate(valid);
                let text = String::from_utf8(bytes).unwrap_or_default();
                Ok(WorkspaceFilePreview {
                    workspace: name,
                    rel_path: clean_rel,
                    size_bytes,
                    is_binary: false,
                    truncated,
                    content: Some(text),
                })
            }
            Err(_) => Ok(WorkspaceFilePreview {
                workspace: name,
                rel_path: clean_rel,
                size_bytes,
                is_binary: true,
                truncated,
                content: None,
            }),
        }
    })
    .await
    .map_err(|e| GatewayError::Internal(format!("preview join: {e}")))?
}

/// Validates and opens a regular file inside `workspace_root/<name>` for zero-buffering streaming download.
pub async fn open_workspace_download(
    workspace_root: PathBuf,
    name: String,
    rel_path: String,
) -> Result<(tokio::fs::File, String), GatewayError> {
    let (std_file, filename) = tokio::task::spawn_blocking(move || {
        let ws_canon = resolve_workspace_dir(&workspace_root, &name)?;
        let (target_file, clean_rel) = resolve_inside_workspace(&ws_canon, &rel_path)?;
        if clean_rel.is_empty() {
            return Err(GatewayError::BadRequest("file path is required".into()));
        }
        let meta = fs::metadata(&target_file).map_err(|_| GatewayError::NotFound)?;
        if !meta.is_file() {
            return Err(GatewayError::BadRequest(
                "target is not a regular file".into(),
            ));
        }
        let filename = target_file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download")
            .to_owned();
        let file = fs::File::open(&target_file).map_err(|_| GatewayError::NotFound)?;
        Ok((file, filename))
    })
    .await
    .map_err(|e| GatewayError::Internal(format!("download resolve join: {e}")))??;

    Ok((tokio::fs::File::from_std(std_file), filename))
}

/// Deletes an idle workspace directory under `workspace_root` (refuses active sessions).
pub async fn delete_workspace(
    workspace_root: PathBuf,
    name: String,
    active_paths: Vec<PathBuf>,
) -> Result<(), GatewayError> {
    tokio::task::spawn_blocking(move || {
        let ws_canon = resolve_workspace_dir(&workspace_root, &name)?;
        if active_paths.iter().any(|p| p == &ws_canon) {
            return Err(GatewayError::Conflict(
                "cannot delete workspace while an active session is mounted on it".into(),
            ));
        }
        fs::remove_dir_all(&ws_canon)
            .map_err(|e| GatewayError::Internal(format!("delete workspace: {e}")))?;
        Ok(())
    })
    .await
    .map_err(|e| GatewayError::Internal(format!("delete workspace join: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lists_previews_blocks_traversal_and_deletes_idle_workspace() {
        let root =
            std::env::temp_dir().join(format!("zelcage-ws-test-{}", uuid::Uuid::now_v7().simple()));
        let demo = root.join("demo");
        let rec = root.join("recordings");
        fs::create_dir_all(&demo).unwrap();
        fs::create_dir_all(&rec).unwrap();
        fs::write(demo.join("hello.txt"), "hello zelcage\n").unwrap();
        fs::write(demo.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();

        let list = list_workspaces(root.clone(), BTreeMap::new(), root.join("shared"))
            .await
            .unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "demo");
        assert_eq!(list[0].status, WorkspaceStatus::Idle);

        let tree = list_workspace_tree(root.clone(), "demo".into(), String::new())
            .await
            .unwrap();
        assert_eq!(tree.entries.len(), 2);

        let prev = preview_workspace_file(root.clone(), "demo".into(), "hello.txt".into())
            .await
            .unwrap();
        assert!(!prev.is_binary);
        assert_eq!(prev.content.as_deref(), Some("hello zelcage\n"));

        let bin = preview_workspace_file(root.clone(), "demo".into(), "bin.dat".into())
            .await
            .unwrap();
        assert!(bin.is_binary);
        assert!(bin.content.is_none());

        // Path traversal and reserved `recordings` must be rejected.
        assert!(
            preview_workspace_file(root.clone(), "demo".into(), "../recordings".into())
                .await
                .is_err()
        );
        assert!(
            delete_workspace(root.clone(), "recordings".into(), Vec::new())
                .await
                .is_err()
        );

        // Active session must block deletion with Conflict.
        let demo_canon = fs::canonicalize(&demo).unwrap();
        assert!(matches!(
            delete_workspace(root.clone(), "demo".into(), vec![demo_canon]).await,
            Err(GatewayError::Conflict(_))
        ));

        // Idle deletion succeeds.
        delete_workspace(root.clone(), "demo".into(), Vec::new())
            .await
            .unwrap();
        assert!(!demo.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
