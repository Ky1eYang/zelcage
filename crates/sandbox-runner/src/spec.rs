//! Pure construction of the `systemd-run … bwrap … zelcage-sandbox-init` argv.

use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use protocol::{SandboxPolicy, SessionId};

use crate::config::RunnerConfig;
use crate::paths::{
    SANDBOX_INIT, SANDBOX_META, SANDBOX_PLUGIN, SANDBOX_SHARED, SANDBOX_ZC_ENC, SANDBOX_ZC_SHELL,
    SANDBOX_ZELLIJ, SessionPaths,
};
use crate::{Result, SandboxError};

/// Minimal `/etc` entries exposed read-only (missing ones are skipped).
const ETC_ALLOWLIST: &[&str] = &[
    "/etc/passwd",
    "/etc/group",
    "/etc/nsswitch.conf",
    "/etc/hosts",
    "/etc/resolv.conf",
    "/etc/localtime",
    "/etc/locale.conf",
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/ssl",
    "/etc/ca-certificates",
    "/etc/terminfo",
    "/etc/profile",
    "/etc/profile.d",
    "/etc/bash.bashrc",
    "/etc/inputrc",
    "/etc/shells",
    "/etc/fonts",
];

/// Top-level dirs that are usually symlinks into `/usr` on merged-usr systems.
const USR_MERGE_DIRS: &[&str] = &["/bin", "/sbin", "/lib", "/lib64"];

/// Fully validated description of one sandbox.
#[derive(Debug, Clone)]
pub struct SandboxSpec {
    pub session_id: SessionId,
    /// Canonical, validated host workspace path (also bound as `$HOME` inside the sandbox).
    pub workspace: PathBuf,
    pub policy: SandboxPolicy,
    /// Initial viewport, enforced by the anchor client's PTY size.
    pub size: crate::anchor::TermSize,
    /// Canonical default terminal character encoding for panes in this session (e.g. `"utf-8"` or `"gbk"`).
    pub encoding: String,
    /// Canonical host tool directories prepended to sandbox `PATH`.
    pub extra_path_entries: Vec<PathBuf>,
    /// Canonical host directories mounted read-only (`--ro-bind` + Landlock RO) to back `extra_path_entries`.
    pub extra_ro_mounts: Vec<PathBuf>,
    /// Optional canonical host directory mounted read-write at `/shared` (`$ZELCAGE_SHARED`).
    pub shared_dir: Option<PathBuf>,
}

impl SandboxSpec {
    pub fn unit_name(&self) -> String {
        unit_name(&self.session_id)
    }
}

pub fn unit_name(id: &SessionId) -> String {
    format!("zelcage-{id}.scope")
}

/// Resolves, creates if missing, canonicalizes, and validates a workspace path.
///
/// Relative paths (e.g. `"my-app"` or `"team/demo"`) are resolved relative to
/// `cfg.workspace_root` (default `~/.zelcage`) and auto-created if absent.
/// Absolute paths and `~/...` paths are also accepted when permitted by policy.
pub async fn resolve_workspace(cfg: &RunnerConfig, raw: &str) -> Result<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(SandboxError::InvalidWorkspace(
            "must not be empty or contain NUL".into(),
        ));
    }

    let path = expand_tilde(trimmed)?;
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(SandboxError::InvalidWorkspace(
            "path must not contain '..'".into(),
        ));
    }

    if path.is_absolute() {
        resolve_absolute_workspace(cfg, &path).await
    } else {
        resolve_relative_workspace(cfg, &path).await
    }
}

fn expand_tilde(trimmed: &str) -> Result<PathBuf> {
    if trimmed == "~" {
        let home = std::env::var_os("HOME")
            .ok_or_else(|| SandboxError::InvalidWorkspace("HOME is not set".into()))?;
        return Ok(PathBuf::from(home));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = std::env::var_os("HOME")
            .ok_or_else(|| SandboxError::InvalidWorkspace("HOME is not set".into()))?;
        return Ok(PathBuf::from(home).join(rest));
    }
    Ok(PathBuf::from(trimmed))
}

async fn resolve_relative_workspace(cfg: &RunnerConfig, rel: &Path) -> Result<PathBuf> {
    let mut segments: Vec<&OsStr> = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(s) => segments.push(s),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(SandboxError::InvalidWorkspace(
                    "invalid relative workspace path".into(),
                ));
            }
        }
    }

    tokio::fs::create_dir_all(&cfg.workspace_root)
        .await
        .map_err(|e| SandboxError::InvalidWorkspace(format!("create workspace root: {e}")))?;
    let root_canon = tokio::fs::canonicalize(&cfg.workspace_root)
        .await
        .map_err(|e| SandboxError::InvalidWorkspace(format!("cannot resolve root: {e}")))?;

    let mut cur = root_canon.clone();
    for (idx, seg) in segments.iter().enumerate() {
        cur.push(seg);
        match tokio::fs::symlink_metadata(&cur).await {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let target = tokio::fs::canonicalize(&cur).await.map_err(|e| {
                        SandboxError::InvalidWorkspace(format!("cannot resolve symlink: {e}"))
                    })?;
                    if !target.starts_with(&root_canon) {
                        return Err(SandboxError::InvalidWorkspace(
                            "workspace symlink escapes workspace root".into(),
                        ));
                    }
                    let t_meta = tokio::fs::metadata(&target)
                        .await
                        .map_err(|e| SandboxError::InvalidWorkspace(e.to_string()))?;
                    if !t_meta.is_dir() {
                        return Err(SandboxError::InvalidWorkspace("not a directory".into()));
                    }
                    cur = target;
                } else if !meta.is_dir() {
                    return Err(SandboxError::InvalidWorkspace("not a directory".into()));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                for rem in &segments[idx + 1..] {
                    cur.push(rem);
                }
                tokio::fs::create_dir_all(&cur).await.map_err(|err| {
                    SandboxError::InvalidWorkspace(format!("cannot create workspace: {err}"))
                })?;
                break;
            }
            Err(e) => {
                return Err(SandboxError::InvalidWorkspace(format!(
                    "cannot inspect: {e}"
                )));
            }
        }
    }

    let canon = tokio::fs::canonicalize(&cur)
        .await
        .map_err(|e| SandboxError::InvalidWorkspace(format!("cannot resolve: {e}")))?;
    let meta = tokio::fs::metadata(&canon)
        .await
        .map_err(|e| SandboxError::InvalidWorkspace(e.to_string()))?;
    if !meta.is_dir() {
        return Err(SandboxError::InvalidWorkspace("not a directory".into()));
    }
    if !canon.starts_with(&root_canon) {
        return Err(SandboxError::InvalidWorkspace(
            "escapes workspace root".into(),
        ));
    }
    check_workspace_policy_with_root(cfg, &canon, Some(&root_canon))?;
    Ok(canon)
}

async fn resolve_absolute_workspace(cfg: &RunnerConfig, path: &Path) -> Result<PathBuf> {
    let root_canon = tokio::fs::canonicalize(&cfg.workspace_root).await.ok();
    match tokio::fs::symlink_metadata(path).await {
        Ok(_) => {
            let canon = tokio::fs::canonicalize(path)
                .await
                .map_err(|e| SandboxError::InvalidWorkspace(format!("cannot resolve: {e}")))?;
            let meta = tokio::fs::metadata(&canon)
                .await
                .map_err(|e| SandboxError::InvalidWorkspace(e.to_string()))?;
            if !meta.is_dir() {
                return Err(SandboxError::InvalidWorkspace("not a directory".into()));
            }
            check_workspace_policy_with_root(cfg, &canon, root_canon.as_deref())?;
            Ok(canon)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let mut ancestor = path;
            let mut tail: Vec<&OsStr> = Vec::new();
            loop {
                if tokio::fs::symlink_metadata(ancestor).await.is_ok() {
                    break;
                }
                let Some(name) = ancestor.file_name() else {
                    return Err(SandboxError::InvalidWorkspace(
                        "cannot locate existing ancestor".into(),
                    ));
                };
                tail.push(name);
                let Some(parent) = ancestor.parent() else {
                    return Err(SandboxError::InvalidWorkspace(
                        "cannot locate existing ancestor".into(),
                    ));
                };
                ancestor = parent;
            }
            let base_canon = tokio::fs::canonicalize(ancestor)
                .await
                .map_err(|err| SandboxError::InvalidWorkspace(format!("cannot resolve: {err}")))?;
            let mut planned = base_canon;
            for seg in tail.iter().rev() {
                planned.push(seg);
            }
            // Validate planned canonical path BEFORE creating any directory.
            check_workspace_policy_with_root(cfg, &planned, root_canon.as_deref())?;
            tokio::fs::create_dir_all(&planned).await.map_err(|err| {
                SandboxError::InvalidWorkspace(format!("cannot create workspace: {err}"))
            })?;
            let canon = tokio::fs::canonicalize(&planned)
                .await
                .map_err(|err| SandboxError::InvalidWorkspace(format!("cannot resolve: {err}")))?;
            let meta = tokio::fs::metadata(&canon)
                .await
                .map_err(|err| SandboxError::InvalidWorkspace(err.to_string()))?;
            if !meta.is_dir() {
                return Err(SandboxError::InvalidWorkspace("not a directory".into()));
            }
            check_workspace_policy_with_root(cfg, &canon, root_canon.as_deref())?;
            Ok(canon)
        }
        Err(e) => Err(SandboxError::InvalidWorkspace(format!(
            "cannot resolve: {e}"
        ))),
    }
}

/// Pure policy check on an already canonical path. O(|roots| + |denied|).
pub fn check_workspace_policy(cfg: &RunnerConfig, canon: &Path) -> Result<()> {
    check_workspace_policy_with_root(cfg, canon, None)
}

/// Validates and resolves configured extra read-only host tool `PATH` directories.
/// Returns `(path_entries, ro_mounts)` where `ro_mounts` safely promotes `.../bin`
/// versioned toolchain prefixes (e.g. `~/.nvm/versions/node/v22/bin` -> `~/.nvm/versions/node/v22`
/// when a sibling `lib/` directory exists and the parent is not a broad/system/sensitive dir).
pub async fn resolve_extra_paths(
    cfg: &RunnerConfig,
    raw_paths: &[String],
) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    if raw_paths.len() > protocol::MAX_EXTRA_PATHS {
        return Err(SandboxError::Config(format!(
            "at most {} extra PATH entries allowed",
            protocol::MAX_EXTRA_PATHS
        )));
    }
    let host_home = match std::env::var_os("HOME").map(PathBuf::from) {
        Some(h) => Some(tokio::fs::canonicalize(&h).await.unwrap_or(h)),
        None => None,
    };
    let state_root = tokio::fs::canonicalize(&cfg.state_root)
        .await
        .unwrap_or_else(|_| cfg.state_root.clone());
    let ws_root = tokio::fs::canonicalize(&cfg.workspace_root)
        .await
        .unwrap_or_else(|_| cfg.workspace_root.clone());

    let mut path_entries: Vec<PathBuf> = Vec::with_capacity(raw_paths.len());
    let mut ro_mounts: Vec<PathBuf> = Vec::with_capacity(raw_paths.len());

    for raw in raw_paths {
        protocol::validate_host_path_entry("extra_paths", raw)
            .map_err(|e| SandboxError::Config(e.to_string()))?;
        let expanded = expand_tilde(raw.trim())?;
        let canon = tokio::fs::canonicalize(&expanded).await.map_err(|e| {
            SandboxError::Config(format!("extra PATH `{raw}` cannot be resolved: {e}"))
        })?;
        let meta = tokio::fs::metadata(&canon).await.map_err(|e| {
            SandboxError::Config(format!("extra PATH `{raw}` metadata failed: {e}"))
        })?;
        if !meta.is_dir() {
            return Err(SandboxError::Config(format!(
                "extra PATH `{raw}` is not a directory"
            )));
        }
        if is_forbidden_extra_path(cfg, &canon, host_home.as_deref(), &state_root, &ws_root) {
            return Err(SandboxError::Config(format!(
                "extra PATH `{raw}` overlaps a protected, system, or workspace directory"
            )));
        }

        let mount_root =
            pick_safe_ro_mount_root(cfg, &canon, host_home.as_deref(), &state_root, &ws_root).await;
        if !path_entries.contains(&canon) {
            path_entries.push(canon);
        }
        if !ro_mounts.contains(&mount_root) {
            ro_mounts.push(mount_root);
        }
    }
    Ok((path_entries, ro_mounts))
}

fn overlaps_denied(cfg: &RunnerConfig, canon: &Path) -> bool {
    cfg.denied_paths
        .iter()
        .any(|d| canon.starts_with(d) || d.starts_with(canon))
}

fn is_forbidden_extra_path(
    cfg: &RunnerConfig,
    canon: &Path,
    host_home: Option<&Path>,
    state_root: &Path,
    ws_root: &Path,
) -> bool {
    if canon == Path::new("/") || overlaps_denied(cfg, canon) {
        return true;
    }
    if host_home.is_some_and(|h| canon == h) {
        return true;
    }
    if canon.starts_with(state_root)
        || state_root.starts_with(canon)
        || canon.starts_with(ws_root)
        || ws_root.starts_with(canon)
    {
        return true;
    }
    for sys_root in ["/etc", "/run", "/tmp", "/proc", "/dev", "/opt/zelcage"] {
        let p = Path::new(sys_root);
        if canon.starts_with(p) || p.starts_with(canon) {
            return true;
        }
    }
    false
}

async fn pick_safe_ro_mount_root(
    cfg: &RunnerConfig,
    canon: &Path,
    host_home: Option<&Path>,
    state_root: &Path,
    ws_root: &Path,
) -> PathBuf {
    if canon.file_name() == Some(OsStr::new("bin"))
        && let Some(parent) = canon.parent()
    {
        let too_broad = matches!(
            parent.to_str(),
            Some("/" | "/usr" | "/usr/local" | "/opt" | "/home" | "/var")
        ) || host_home.is_some_and(|h| {
            parent == h || parent == h.join(".local") || parent == h.join(".cargo")
        }) || is_forbidden_extra_path(cfg, parent, host_home, state_root, ws_root);

        if !too_broad
            && tokio::fs::metadata(parent.join("lib"))
                .await
                .is_ok_and(|m| m.is_dir())
        {
            return parent.to_path_buf();
        }
    }
    canon.to_path_buf()
}

/// Resolves, creates if absent, canonicalizes, and validates the shared RW output directory.
/// Defaults to `<workspace_root>/shared` when `raw` is `None` or empty.
pub async fn resolve_shared_dir(cfg: &RunnerConfig, raw: Option<&str>) -> Result<PathBuf> {
    let target = match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => {
            protocol::validate_host_path_entry("shared_dir", custom)
                .map_err(|e| SandboxError::Config(e.to_string()))?;
            expand_tilde(custom)?
        }
        None => cfg.workspace_root.join("shared"),
    };
    resolve_absolute_workspace(cfg, &target).await
}

fn check_workspace_policy_with_root(
    cfg: &RunnerConfig,
    canon: &Path,
    canonical_workspace_root: Option<&Path>,
) -> Result<()> {
    if canon == Path::new("/") {
        return Err(SandboxError::InvalidWorkspace(
            "refusing to mount filesystem root".into(),
        ));
    }
    if cfg
        .denied_paths
        .iter()
        .any(|d| canon.starts_with(d) || d.starts_with(canon))
    {
        return Err(SandboxError::InvalidWorkspace(
            "overlaps a protected path".into(),
        ));
    }
    let in_ws_root = canon.starts_with(&cfg.workspace_root)
        || canonical_workspace_root.is_some_and(|r| canon.starts_with(r));
    let in_extra_root = cfg
        .allowed_workspace_roots
        .iter()
        .any(|r| canon.starts_with(r) && canon != r);
    if !in_ws_root && !in_extra_root {
        if cfg.allowed_workspace_roots.iter().any(|r| canon == r) {
            return Err(SandboxError::InvalidWorkspace(
                "workspace must be a sub-directory of an allowed root".into(),
            ));
        }
        return Err(SandboxError::InvalidWorkspace(
            "outside of allowed workspace roots".into(),
        ));
    }
    Ok(())
}

fn push<S: Into<OsString>>(argv: &mut Vec<OsString>, items: impl IntoIterator<Item = S>) {
    argv.extend(items.into_iter().map(Into::into));
}

fn bind(argv: &mut Vec<OsString>, flag: &str, src: &Path, dst: &Path) {
    push(argv, [OsString::from(flag), src.into(), dst.into()]);
}

/// Inspects merged-usr symlinks on the host (blocking `readlink`, startup-time
/// cheap; call from `spawn_blocking` if used on a hot path).
pub fn host_usr_layout() -> Vec<(PathBuf, Option<PathBuf>)> {
    USR_MERGE_DIRS
        .iter()
        .map(|d| {
            let p = PathBuf::from(d);
            let target = std::fs::read_link(&p).ok();
            (p, target)
        })
        .collect()
}

/// Builds the complete argv. Pure function of its inputs → unit testable.
#[allow(clippy::too_many_lines)] // linear, declarative argv assembly
pub fn build_argv(
    cfg: &RunnerConfig,
    spec: &SandboxSpec,
    paths: &SessionPaths,
    usr_layout: &[(PathBuf, Option<PathBuf>)],
) -> Vec<OsString> {
    let p = &spec.policy;
    let mut a: Vec<OsString> = Vec::with_capacity(128);

    // --- systemd-run: cgroup v2 limits -------------------------------------------------
    push(&mut a, [cfg.systemd_run.as_os_str().to_owned()]);
    push(
        &mut a,
        [
            "--user".to_owned(),
            "--scope".to_owned(),
            "--quiet".to_owned(),
            "--collect".to_owned(),
            format!("--unit={}", spec.unit_name()),
            format!("--slice={}", cfg.slice),
            "-p".to_owned(),
            format!("MemoryMax={}M", p.memory_max_mb),
            "-p".to_owned(),
            "MemorySwapMax=0".to_owned(),
            "-p".to_owned(),
            "OOMPolicy=continue".to_owned(),
            "-p".to_owned(),
            format!("CPUQuota={}%", p.cpu_quota_percent),
            "-p".to_owned(),
            format!("TasksMax={}", p.tasks_max),
            "--".to_owned(),
        ],
    );

    // --- bwrap: namespaces + filesystem view -------------------------------------------
    push(&mut a, [cfg.bwrap.as_os_str().to_owned()]);
    push(
        &mut a,
        [
            "--new-session",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--unshare-cgroup-try",
            "--hostname",
            "zelcage",
        ],
    );
    if cfg.die_with_parent {
        push(&mut a, ["--die-with-parent"]);
    }
    let net_mode = p.effective_network_mode();
    if !matches!(net_mode, protocol::NetworkMode::Host) {
        push(&mut a, ["--unshare-net"]);
    }
    bind(&mut a, "--ro-bind", Path::new("/usr"), Path::new("/usr"));
    for (dir, target) in usr_layout {
        match target {
            Some(t) => push(&mut a, [OsString::from("--symlink"), t.into(), dir.into()]),
            None => bind(&mut a, "--ro-bind-try", dir, dir),
        }
    }
    let isolate_etc = !matches!(net_mode, protocol::NetworkMode::Host);
    for e in ETC_ALLOWLIST {
        if isolate_etc && matches!(*e, "/etc/hosts" | "/etc/resolv.conf") {
            continue;
        }
        bind(&mut a, "--ro-bind-try", Path::new(e), Path::new(e));
    }
    if isolate_etc {
        bind(
            &mut a,
            "--ro-bind",
            &paths.host_etc_hosts(),
            Path::new("/etc/hosts"),
        );
        bind(
            &mut a,
            "--ro-bind",
            &paths.host_etc_resolv_conf(),
            Path::new("/etc/resolv.conf"),
        );
    }
    push(
        &mut a,
        [
            "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--tmpfs", "/run",
        ],
    );
    push(&mut a, ["--tmpfs", "/home"]);
    bind(&mut a, "--bind", &paths.home_dir, Path::new(SANDBOX_META));
    bind(&mut a, "--bind", &paths.socket_dir, &paths.socket_dir);
    for ro_mount in &spec.extra_ro_mounts {
        bind(&mut a, "--ro-bind", ro_mount, ro_mount);
    }
    // Mount RW workspace & shared output dir AFTER extra RO mounts so they can never be shadowed RO.
    bind(&mut a, "--bind", &spec.workspace, &spec.workspace);
    if let Some(shared) = &spec.shared_dir {
        bind(&mut a, "--bind", shared, Path::new(SANDBOX_SHARED));
    }
    bind(
        &mut a,
        "--ro-bind",
        &cfg.zellij_bin,
        Path::new(SANDBOX_ZELLIJ),
    );
    bind(&mut a, "--ro-bind", &cfg.init_bin, Path::new(SANDBOX_INIT));
    push(
        &mut a,
        [
            "--symlink",
            "zelcage-sandbox-init",
            SANDBOX_ZC_ENC,
            "--symlink",
            "zelcage-sandbox-init",
            SANDBOX_ZC_SHELL,
        ],
    );
    bind(
        &mut a,
        "--ro-bind",
        &cfg.plugin_wasm,
        Path::new(SANDBOX_PLUGIN),
    );

    // Environment: start clean, expose only what the session needs.
    push(&mut a, ["--clearenv"]);
    let socket = paths.socket_dir.as_os_str().to_owned();
    let mut path_parts: Vec<OsString> = spec
        .extra_path_entries
        .iter()
        .map(|p| p.as_os_str().to_owned())
        .collect();
    if spec.shared_dir.is_some() {
        path_parts.push(OsString::from(format!("{SANDBOX_SHARED}/bin")));
    }
    path_parts.push(OsString::from(
        "/usr/local/bin:/usr/bin:/bin:/opt/zelcage/bin",
    ));
    let mut path_env = OsString::new();
    for (idx, part) in path_parts.iter().enumerate() {
        if idx > 0 {
            path_env.push(":");
        }
        path_env.push(part);
    }

    let env: [(&str, OsString); 14] = [
        ("HOME", spec.workspace.as_os_str().to_owned()),
        ("USER", "zelcage".into()),
        ("SHELL", cfg.shell.as_os_str().to_owned()),
        ("ZELCAGE_REAL_SHELL", cfg.shell.as_os_str().to_owned()),
        ("ZELCAGE_ENCODING", OsString::from(&spec.encoding)),
        ("PATH", path_env),
        ("TERM", "xterm-256color".into()),
        ("LANG", "C.UTF-8".into()),
        ("ZELLIJ_SOCKET_DIR", socket),
        ("XDG_RUNTIME_DIR", "/tmp".into()),
        (
            "XDG_CONFIG_HOME",
            SessionPaths::sandbox_xdg_config().into_os_string(),
        ),
        (
            "XDG_CACHE_HOME",
            SessionPaths::sandbox_xdg_cache().into_os_string(),
        ),
        ("ZDOTDIR", SANDBOX_META.into()),
        (
            "ZELCAGE_BASHRC",
            SessionPaths::sandbox_bashrc().into_os_string(),
        ),
    ];
    for (k, v) in env {
        push(&mut a, [OsString::from("--setenv"), k.into(), v]);
    }
    if spec.shared_dir.is_some() {
        push(
            &mut a,
            [
                OsString::from("--setenv"),
                OsString::from("ZELCAGE_SHARED"),
                OsString::from(SANDBOX_SHARED),
            ],
        );
    }
    push(
        &mut a,
        [
            OsString::from("--chdir"),
            spec.workspace.as_os_str().to_owned(),
        ],
    );

    // --- init inside the sandbox -------------------------------------------------------
    push(&mut a, [OsString::from("--"), SANDBOX_INIT.into()]);
    push(
        &mut a,
        [
            OsString::from("--session"),
            spec.session_id.as_str().into(),
            "--zellij".into(),
            SANDBOX_ZELLIJ.into(),
            "--config".into(),
            SessionPaths::sandbox_config_file().into(),
            "--layout".into(),
            SessionPaths::sandbox_layout_file().into(),
        ],
    );
    if matches!(net_mode, protocol::NetworkMode::RestrictedEgress) {
        push(
            &mut a,
            [
                OsString::from("--egress-socket"),
                paths.egress_socket().into(),
            ],
        );
    }
    for ro in ["/usr", "/etc", "/opt/zelcage", "/proc"] {
        push(&mut a, ["--ro", ro]);
    }
    for ro_mount in &spec.extra_ro_mounts {
        push(
            &mut a,
            [OsString::from("--ro"), ro_mount.as_os_str().to_owned()],
        );
    }
    for (dir, target) in usr_layout {
        if target.is_none() {
            push(&mut a, [OsString::from("--ro"), dir.into()]);
        }
    }
    for rw in [
        Path::new("/dev"),
        Path::new("/tmp"),
        Path::new(SANDBOX_META),
    ] {
        push(&mut a, [OsString::from("--rw"), rw.into()]);
    }
    push(
        &mut a,
        [
            OsString::from("--rw"),
            paths.socket_dir.as_os_str().to_owned(),
        ],
    );
    push(
        &mut a,
        [
            OsString::from("--rw"),
            spec.workspace.as_os_str().to_owned(),
        ],
    );
    if spec.shared_dir.is_some() {
        push(&mut a, ["--rw", SANDBOX_SHARED]);
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn cfg() -> RunnerConfig {
        RunnerConfig {
            state_root: "/run/user/1000/zellij-gw".into(),
            zellij_bin: "/usr/bin/zellij".into(),
            init_bin: "/x/zelcage-sandbox-init".into(),
            plugin_wasm: "/x/p.wasm".into(),
            shell: "/bin/bash".into(),
            slice: "zelcage.slice".into(),
            workspace_root: "/home/u/.zelcage".into(),
            allowed_workspace_roots: vec!["/home/u".into()],
            denied_paths: vec!["/home/u/.ssh".into()],
            systemd_run: "/usr/bin/systemd-run".into(),
            systemctl: "/usr/bin/systemctl".into(),
            bwrap: "/usr/bin/bwrap".into(),
            spawn_timeout: Duration::from_secs(1),
            ctl_timeout: Duration::from_secs(1),
            ctl_concurrency: 4,
            die_with_parent: true,
            recordings_dir: "/home/u/.zelcage/recordings".into(),
            max_recording_bytes: crate::DEFAULT_MAX_RECORDING_BYTES,
            agg_bin: None,
            agg_font_family: None,
            agg_font_dir: None,
        }
    }

    fn spec(net: bool) -> SandboxSpec {
        SandboxSpec {
            session_id: SessionId::parse("0193a1b2c3d47e8f9a0b1c2d3e4f5a6b").unwrap(),
            workspace: "/home/u/proj".into(),
            policy: SandboxPolicy {
                network_enabled: net,
                ..SandboxPolicy::default()
            },
            size: crate::anchor::TermSize {
                cols: 120,
                rows: 40,
            },
            encoding: protocol::DEFAULT_ENCODING.to_owned(),
            extra_path_entries: Vec::new(),
            extra_ro_mounts: Vec::new(),
            shared_dir: None,
        }
    }

    #[test]
    fn binds_home_to_workspace_and_mounts_extra_paths_and_shared_dir() {
        let c = cfg();
        let mut s = spec(true);
        s.extra_path_entries = vec!["/home/u/.nvm/v22/bin".into()];
        s.extra_ro_mounts = vec!["/home/u/.nvm/v22".into()];
        s.shared_dir = Some("/home/u/.zelcage/shared".into());
        let paths = SessionPaths::new(&c.state_root, &s.session_id);
        let a: Vec<String> = build_argv(&c, &s, &paths, &[])
            .into_iter()
            .map(|o| o.to_string_lossy().into_owned())
            .collect();
        // HOME must point directly to the session workspace.
        let home_idx = a
            .windows(3)
            .position(|w| w == ["--setenv", "HOME", "/home/u/proj"]);
        assert!(
            home_idx.is_some(),
            "HOME should be bound to workspace: {a:?}"
        );
        // Meta dir carries XDG_CONFIG_HOME and ZELCAGE_BASHRC so workspace stays clean.
        assert!(
            a.windows(3)
                .any(|w| w == ["--setenv", "XDG_CONFIG_HOME", "/run/zelcage-meta/.config"])
        );
        assert!(
            a.windows(3)
                .any(|w| w == ["--setenv", "ZELCAGE_BASHRC", "/run/zelcage-meta/.bashrc"])
        );
        // Extra tool prefix mounted RO + Landlock RO; PATH includes extra dir and /shared/bin.
        assert!(
            a.windows(3)
                .any(|w| w == ["--ro-bind", "/home/u/.nvm/v22", "/home/u/.nvm/v22"])
        );
        assert!(a.windows(2).any(|w| w == ["--ro", "/home/u/.nvm/v22"]));
        let path_val = a
            .windows(3)
            .find(|w| w[0] == "--setenv" && w[1] == "PATH")
            .map_or("", |w| w[2].as_str());
        assert!(path_val.starts_with("/home/u/.nvm/v22/bin:/shared/bin:"));
        // Shared output dir mounted RW at /shared + Landlock RW + ZELCAGE_SHARED.
        assert!(
            a.windows(3)
                .any(|w| w == ["--bind", "/home/u/.zelcage/shared", "/shared"])
        );
        assert!(a.windows(2).any(|w| w == ["--rw", "/shared"]));
        assert!(
            a.windows(3)
                .any(|w| w == ["--setenv", "ZELCAGE_SHARED", "/shared"])
        );
    }

    fn argv_str(net: bool) -> Vec<String> {
        let c = cfg();
        let s = spec(net);
        let paths = SessionPaths::new(&c.state_root, &s.session_id);
        let layout = vec![
            ("/bin".into(), Some("usr/bin".into())),
            ("/lib64".into(), None),
        ];
        build_argv(&c, &s, &paths, &layout)
            .into_iter()
            .map(|o| o.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn has_cgroup_limits_and_namespaces() {
        let a = argv_str(false);
        assert_eq!(a[0], "/usr/bin/systemd-run");
        assert!(a.contains(&"--unit=zelcage-0193a1b2c3d47e8f9a0b1c2d3e4f5a6b.scope".to_owned()));
        assert!(a.contains(&"MemoryMax=2048M".to_owned()));
        assert!(a.contains(&"OOMPolicy=continue".to_owned()));
        assert!(a.contains(&"CPUQuota=200%".to_owned()));
        assert!(a.contains(&"TasksMax=256".to_owned()));
        assert!(a.contains(&"--unshare-net".to_owned()));
        assert!(a.contains(&"--unshare-pid".to_owned()));
        assert!(a.contains(&"--clearenv".to_owned()));
        assert!(a.contains(&SANDBOX_ZC_ENC.to_owned()));
        assert!(a.contains(&SANDBOX_ZC_SHELL.to_owned()));
        assert!(a.contains(&"ZELCAGE_REAL_SHELL".to_owned()));
        assert!(a.contains(&"ZELCAGE_ENCODING".to_owned()));
    }

    #[test]
    fn network_opt_in() {
        assert!(!argv_str(true).contains(&"--unshare-net".to_owned()));
        assert!(!argv_str(true).contains(&"--egress-socket".to_owned()));

        let c = cfg();
        let mut s = spec(true);
        s.policy.network_mode = Some(protocol::NetworkMode::RestrictedEgress);
        let paths = SessionPaths::new(&c.state_root, &s.session_id);
        let layout = vec![("/bin".into(), Some("usr/bin".into()))];
        let restricted: Vec<String> = build_argv(&c, &s, &paths, &layout)
            .into_iter()
            .map(|o| o.to_string_lossy().into_owned())
            .collect();
        assert!(restricted.contains(&"--unshare-net".to_owned()));
        assert!(restricted.contains(&"--egress-socket".to_owned()));
        assert!(restricted.contains(&paths.egress_socket().to_string_lossy().into_owned()));
        assert!(restricted.contains(&paths.host_etc_hosts().to_string_lossy().into_owned()));
        assert!(restricted.contains(&paths.host_etc_resolv_conf().to_string_lossy().into_owned()));
        let host_argv = argv_str(true);
        assert!(!host_argv.contains(&paths.host_etc_hosts().to_string_lossy().into_owned()));
        assert!(!host_argv.contains(&paths.host_etc_resolv_conf().to_string_lossy().into_owned()));
        assert!(host_argv.windows(3).any(|w| {
            w[0] == "--ro-bind-try" && w[1] == "/etc/resolv.conf" && w[2] == "/etc/resolv.conf"
        }));

        let disabled_argv = argv_str(false);
        assert!(disabled_argv.contains(&paths.host_etc_hosts().to_string_lossy().into_owned()));
        assert!(
            disabled_argv.contains(&paths.host_etc_resolv_conf().to_string_lossy().into_owned())
        );
    }

    #[test]
    fn home_is_not_exposed() {
        let a = argv_str(false).join(" ");
        assert!(a.contains("--tmpfs /home"));
        assert!(!a.contains("/home/u/.ssh"));
        assert!(a.contains("--bind /home/u/proj /home/u/proj"));
    }

    #[test]
    fn workspace_policy() {
        let c = cfg();
        assert!(check_workspace_policy(&c, Path::new("/home/u/proj")).is_ok());
        assert!(check_workspace_policy(&c, Path::new("/home/u/.zelcage")).is_ok());
        assert!(check_workspace_policy(&c, Path::new("/home/u/.zelcage/app")).is_ok());
        assert!(check_workspace_policy(&c, Path::new("/home/u")).is_err());
        assert!(check_workspace_policy(&c, Path::new("/etc")).is_err());
        assert!(check_workspace_policy(&c, Path::new("/home/u/.ssh/keys")).is_err());
    }

    #[tokio::test]
    async fn resolve_relative_and_auto_create_workspace() {
        let base = std::env::temp_dir().join(format!("zc-spec-{}", uuid::Uuid::now_v7().simple()));
        let ws_root = base.join("ws-root");
        let extra = base.join("extra");
        let denied = base.join("denied");
        let outside = base.join("outside");
        std::fs::create_dir_all(&extra).unwrap();
        std::fs::create_dir_all(&denied).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let mut c = cfg();
        c.workspace_root = ws_root.clone();
        c.allowed_workspace_roots = vec![ws_root.clone(), extra.clone()];
        c.denied_paths = vec![denied.clone()];

        // Relative path creates directory under workspace_root.
        let rel = resolve_workspace(&c, "my-app").await.unwrap();
        assert_eq!(rel, ws_root.canonicalize().unwrap().join("my-app"));
        assert!(rel.is_dir());

        // Nested relative path creates parent and leaf dirs.
        let nested = resolve_workspace(&c, "team/api").await.unwrap();
        assert!(nested.ends_with("team/api") && nested.is_dir());

        // "." resolves to workspace_root itself.
        let dot = resolve_workspace(&c, ".").await.unwrap();
        assert_eq!(dot, ws_root.canonicalize().unwrap());

        // Traversal via ".." is rejected.
        assert!(resolve_workspace(&c, "../outside").await.is_err());

        // Symlink inside workspace_root pointing outside is rejected.
        std::os::unix::fs::symlink(&outside, ws_root.join("escape-link")).unwrap();
        assert!(resolve_workspace(&c, "escape-link/sub").await.is_err());

        // Absolute missing path inside extra allowed root is auto-created.
        let abs_ok = resolve_workspace(&c, extra.join("proj").to_str().unwrap())
            .await
            .unwrap();
        assert!(abs_ok.is_dir());

        // Disallowed absolute path fails BEFORE creating any directory.
        let bad_missing = outside.join("should-not-exist");
        assert!(
            resolve_workspace(&c, bad_missing.to_str().unwrap())
                .await
                .is_err()
        );
        assert!(!bad_missing.exists());

        // Protected denied path is rejected.
        assert!(
            resolve_workspace(&c, denied.join("sub").to_str().unwrap())
                .await
                .is_err()
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
