//! Pure construction of the `systemd-run … bwrap … zelcage-sandbox-init` argv.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use protocol::{SandboxPolicy, SessionId};

use crate::config::RunnerConfig;
use crate::paths::{SANDBOX_HOME, SANDBOX_INIT, SANDBOX_PLUGIN, SANDBOX_ZELLIJ, SessionPaths};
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
    /// Canonical, validated host workspace path.
    pub workspace: PathBuf,
    pub policy: SandboxPolicy,
    /// Initial viewport, enforced by the anchor client's PTY size.
    pub size: crate::anchor::TermSize,
}

impl SandboxSpec {
    pub fn unit_name(&self) -> String {
        unit_name(&self.session_id)
    }
}

pub fn unit_name(id: &SessionId) -> String {
    format!("zelcage-{id}.scope")
}

/// Canonicalizes and validates a workspace path (async: touches the filesystem).
pub async fn resolve_workspace(cfg: &RunnerConfig, raw: &str) -> Result<PathBuf> {
    let p = Path::new(raw);
    if !p.is_absolute() {
        return Err(SandboxError::InvalidWorkspace(
            "must be an absolute path".into(),
        ));
    }
    let canon = tokio::fs::canonicalize(p)
        .await
        .map_err(|e| SandboxError::InvalidWorkspace(format!("cannot resolve: {e}")))?;
    let meta = tokio::fs::metadata(&canon)
        .await
        .map_err(|e| SandboxError::InvalidWorkspace(e.to_string()))?;
    if !meta.is_dir() {
        return Err(SandboxError::InvalidWorkspace("not a directory".into()));
    }
    check_workspace_policy(cfg, &canon)?;
    Ok(canon)
}

/// Pure policy check on an already canonical path. O(|roots| + |denied|).
pub fn check_workspace_policy(cfg: &RunnerConfig, canon: &Path) -> Result<()> {
    if !cfg
        .allowed_workspace_roots
        .iter()
        .any(|r| canon.starts_with(r))
    {
        return Err(SandboxError::InvalidWorkspace(
            "outside of allowed workspace roots".into(),
        ));
    }
    // Reject the root itself (e.g. all of $HOME) and anything overlapping secrets.
    if cfg.allowed_workspace_roots.iter().any(|r| canon == r) {
        return Err(SandboxError::InvalidWorkspace(
            "workspace must be a sub-directory of an allowed root".into(),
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
    if !p.network_enabled {
        push(&mut a, ["--unshare-net"]);
    }
    bind(&mut a, "--ro-bind", Path::new("/usr"), Path::new("/usr"));
    for (dir, target) in usr_layout {
        match target {
            Some(t) => push(&mut a, [OsString::from("--symlink"), t.into(), dir.into()]),
            None => bind(&mut a, "--ro-bind-try", dir, dir),
        }
    }
    for e in ETC_ALLOWLIST {
        bind(&mut a, "--ro-bind-try", Path::new(e), Path::new(e));
    }
    push(
        &mut a,
        [
            "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--tmpfs", "/run",
        ],
    );
    push(&mut a, ["--tmpfs", "/home"]);
    bind(&mut a, "--bind", &paths.home_dir, Path::new(SANDBOX_HOME));
    bind(&mut a, "--bind", &paths.socket_dir, &paths.socket_dir);
    bind(&mut a, "--bind", &spec.workspace, &spec.workspace);
    bind(
        &mut a,
        "--ro-bind",
        &cfg.zellij_bin,
        Path::new(SANDBOX_ZELLIJ),
    );
    bind(&mut a, "--ro-bind", &cfg.init_bin, Path::new(SANDBOX_INIT));
    bind(
        &mut a,
        "--ro-bind",
        &cfg.plugin_wasm,
        Path::new(SANDBOX_PLUGIN),
    );

    // Environment: start clean, expose only what the session needs.
    push(&mut a, ["--clearenv"]);
    let socket = paths.socket_dir.as_os_str().to_owned();
    let env: [(&str, OsString); 8] = [
        ("HOME", SANDBOX_HOME.into()),
        ("USER", "zelcage".into()),
        ("SHELL", cfg.shell.as_os_str().to_owned()),
        (
            "PATH",
            "/usr/local/bin:/usr/bin:/bin:/opt/zelcage/bin".into(),
        ),
        ("TERM", "xterm-256color".into()),
        ("LANG", "C.UTF-8".into()),
        ("ZELLIJ_SOCKET_DIR", socket),
        ("XDG_RUNTIME_DIR", "/tmp".into()),
    ];
    for (k, v) in env {
        push(&mut a, [OsString::from("--setenv"), k.into(), v]);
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
    for ro in ["/usr", "/etc", "/opt/zelcage", "/proc"] {
        push(&mut a, ["--ro", ro]);
    }
    for (dir, target) in usr_layout {
        if target.is_none() {
            push(&mut a, [OsString::from("--ro"), dir.into()]);
        }
    }
    for rw in [
        Path::new("/dev"),
        Path::new("/tmp"),
        Path::new(SANDBOX_HOME),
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
            allowed_workspace_roots: vec!["/home/u".into()],
            denied_paths: vec!["/home/u/.ssh".into()],
            systemd_run: "/usr/bin/systemd-run".into(),
            systemctl: "/usr/bin/systemctl".into(),
            bwrap: "/usr/bin/bwrap".into(),
            spawn_timeout: Duration::from_secs(1),
            ctl_timeout: Duration::from_secs(1),
            ctl_concurrency: 4,
            die_with_parent: true,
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
        }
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
    }

    #[test]
    fn network_opt_in() {
        assert!(!argv_str(true).contains(&"--unshare-net".to_owned()));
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
        assert!(check_workspace_policy(&c, Path::new("/home/u")).is_err());
        assert!(check_workspace_policy(&c, Path::new("/etc")).is_err());
        assert!(check_workspace_policy(&c, Path::new("/home/u/.ssh/keys")).is_err());
    }
}
