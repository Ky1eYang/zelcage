//! Runner configuration (resolved once at startup).

use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::recorder::DEFAULT_MAX_RECORDING_BYTES;
use crate::{Result, SandboxError};

/// Default Nerd Font / monospace fallback chain for `agg --font-family`.
pub const DEFAULT_AGG_FONT_FAMILY: &str =
    "JetBrainsMono Nerd Font,FiraCode Nerd Font,MesloLGS NF,JetBrains Mono,DejaVu Sans Mono";

#[derive(Debug, Clone)]
pub struct RunnerConfig {
    /// Root for per-session state, default `$XDG_RUNTIME_DIR/zellij-gw`.
    pub state_root: PathBuf,
    /// Host zellij binary (bind-mounted read-only into the sandbox).
    pub zellij_bin: PathBuf,
    /// Host `zelcage-sandbox-init` binary.
    pub init_bin: PathBuf,
    /// Host path of the compiled `zellij-bridge-plugin.wasm`.
    pub plugin_wasm: PathBuf,
    /// Shell used for panes, path *inside* the sandbox.
    pub shell: PathBuf,
    /// systemd slice for session scopes.
    pub slice: String,
    /// Base directory for relative and auto-generated session workspaces (default `$HOME/.zelcage`).
    pub workspace_root: PathBuf,
    /// Workspaces must canonicalize to a descendant of one of these roots (or inside `workspace_root`).
    pub allowed_workspace_roots: Vec<PathBuf>,
    /// Host paths that must never be exposed (checked against workspaces).
    pub denied_paths: Vec<PathBuf>,
    pub systemd_run: PathBuf,
    pub systemctl: PathBuf,
    pub bwrap: PathBuf,
    /// Bound on sandbox startup (spawn → READY).
    pub spawn_timeout: Duration,
    /// Bound on each zellij CLI call.
    pub ctl_timeout: Duration,
    /// Max concurrent zellij CLI child processes across all sessions (fairness, FIFO).
    pub ctl_concurrency: usize,
    /// Tie sandbox lifetime to the gateway process (`bwrap --die-with-parent`).
    pub die_with_parent: bool,
    /// Persistent directory for asciicast v2 `.cast` recordings (default `<workspace_root>/recordings`).
    pub recordings_dir: PathBuf,
    /// Hard per-recording byte limit (default 100 MiB).
    pub max_recording_bytes: u64,
    /// Optional host `agg` binary for GIF export (auto-detected via `PATH`).
    pub agg_bin: Option<PathBuf>,
    /// Optional font family list passed to `agg --font-family`.
    pub agg_font_family: Option<String>,
    /// Optional custom font directory passed to `agg --font-dir`.
    pub agg_font_dir: Option<PathBuf>,
}

impl RunnerConfig {
    /// Builds a config from conventional locations. Runs at startup only
    /// (blocking `PATH` lookup is acceptable here).
    pub fn discover(plugin_wasm: PathBuf, init_bin: PathBuf) -> Result<Self> {
        let runtime = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .ok_or_else(|| SandboxError::Config("XDG_RUNTIME_DIR is not set".into()))?;
        let home = env::var_os("HOME").map(PathBuf::from);
        let find = |name: &str| {
            which(name).ok_or_else(|| SandboxError::Config(format!("`{name}` not found in PATH")))
        };
        let denied_paths = home
            .iter()
            .flat_map(|h| {
                let canon_h = std::fs::canonicalize(h).unwrap_or_else(|_| h.clone());
                [
                    ".ssh",
                    ".aws",
                    ".gnupg",
                    ".kube",
                    ".docker",
                    ".config/gcloud",
                    ".netrc",
                ]
                .into_iter()
                .map(move |p| canon_h.join(p))
            })
            .collect();
        let workspace_root = home
            .as_ref()
            .map_or_else(|| PathBuf::from("/tmp/zelcage"), |h| h.join(".zelcage"));
        let recordings_dir = workspace_root.join("recordings");
        Ok(Self {
            state_root: runtime.join("zellij-gw"),
            zellij_bin: find("zellij")?,
            init_bin,
            plugin_wasm,
            shell: PathBuf::from("/bin/bash"),
            slice: "zelcage.slice".into(),
            workspace_root: workspace_root.clone(),
            allowed_workspace_roots: vec![workspace_root],
            denied_paths,
            systemd_run: find("systemd-run")?,
            systemctl: find("systemctl")?,
            bwrap: find("bwrap")?,
            spawn_timeout: Duration::from_secs(15),
            ctl_timeout: Duration::from_secs(10),
            ctl_concurrency: 32,
            die_with_parent: true,
            recordings_dir,
            max_recording_bytes: DEFAULT_MAX_RECORDING_BYTES,
            agg_bin: which("agg"),
            agg_font_family: Some(DEFAULT_AGG_FONT_FAMILY.into()),
            agg_font_dir: None,
        })
    }
}

/// Minimal `which(1)`: O(|PATH|).
pub fn which(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
