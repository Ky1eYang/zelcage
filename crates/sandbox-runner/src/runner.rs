//! Spawning and destroying sandboxes.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use protocol::SessionId;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::net::UnixDatagram;
use tokio::process::{Child, Command};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::anchor::AnchorClient;
use crate::cgroup::{self, CgroupStats};
use crate::config::RunnerConfig;
use crate::egress::EgressProxyHandle;
use crate::files;
use crate::paths::SessionPaths;
use crate::process::run_bounded;
use crate::recorder::CastRecorder;
use crate::spec::{self, SandboxSpec};
use crate::zellij_ctl::ZellijCtl;
use crate::{Result, SandboxError};

/// Line printed by `zelcage-sandbox-init` once the zellij server is up.
pub const READY_LINE: &str = "ZELCAGE_READY";
/// Max bytes per forwarded log line (O(1) per line).
const LOG_LINE_CAP: usize = 512;

#[derive(Debug, Clone)]
pub struct SandboxRunner {
    cfg: Arc<RunnerConfig>,
    ctl_permits: Arc<Semaphore>,
    usr_layout: Arc<Vec<(PathBuf, Option<PathBuf>)>>,
}

impl SandboxRunner {
    pub fn new(cfg: RunnerConfig) -> Self {
        let permits = Arc::new(Semaphore::new(cfg.ctl_concurrency.max(1)));
        Self {
            cfg: Arc::new(cfg),
            ctl_permits: permits,
            usr_layout: Arc::new(spec::host_usr_layout()),
        }
    }

    pub fn config(&self) -> &RunnerConfig {
        &self.cfg
    }

    pub fn paths(&self, id: &SessionId) -> SessionPaths {
        SessionPaths::new(&self.cfg.state_root, id)
    }

    pub fn ctl(&self, id: &SessionId) -> ZellijCtl {
        ZellijCtl::new(
            self.cfg.zellij_bin.clone(),
            &self.paths(id),
            id.clone(),
            self.cfg.ctl_timeout,
            Arc::clone(&self.ctl_permits),
        )
    }

    /// Launches a sandbox and waits (bounded) for the READY handshake.
    pub async fn spawn(&self, spec: SandboxSpec) -> Result<SandboxHandle> {
        self.spawn_with_recorder(spec, None).await
    }

    /// Launches a sandbox with an optional outer-PTY asciicast v2 recorder.
    #[tracing::instrument(skip_all, fields(session_id = %spec.session_id))]
    pub async fn spawn_with_recorder(
        &self,
        spec: SandboxSpec,
        recorder: Option<Arc<CastRecorder>>,
    ) -> Result<SandboxHandle> {
        let paths = self.paths(&spec.session_id);
        files::prepare(&paths, &self.cfg.shell).await?;
        let egress_proxy = if matches!(
            spec.policy.effective_network_mode(),
            protocol::NetworkMode::RestrictedEgress
        ) {
            match EgressProxyHandle::start(
                paths.egress_socket(),
                &spec.policy.effective_egress_policy(),
            ) {
                Ok(proxy) => Some(proxy),
                Err(e) => {
                    let _ = files::cleanup(&paths).await;
                    return Err(e);
                }
            }
        } else {
            None
        };
        let argv = spec::build_argv(&self.cfg, &spec, &paths, &self.usr_layout);
        let Some((program, rest)) = argv.split_first() else {
            if let Some(proxy) = egress_proxy {
                proxy.shutdown().await;
            }
            let _ = files::cleanup(&paths).await;
            return Err(SandboxError::Config("empty argv".into()));
        };
        let mut cmd = Command::new(program);
        cmd.args(rest)
            .env_remove("ZELLIJ")
            .env_remove("ZELLIJ_SESSION_NAME")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // CONCURRENCY: dropping the handle without `destroy()` SIGKILLs
            // bwrap, which tears down the whole PID namespace → no orphans.
            .kill_on_drop(true);
        debug!(?argv, "spawning sandbox");
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                if let Some(proxy) = egress_proxy {
                    proxy.shutdown().await;
                }
                let _ = files::cleanup(&paths).await;
                return Err(e.into());
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let id = spec.session_id.clone();
        let logger = tokio::spawn(forward_logs(id.clone(), stdout, stderr, ready_tx));

        let unit = spec.unit_name();
        let mut handle = SandboxHandle {
            session_id: id,
            paths,
            unit,
            cgroup: None,
            child,
            logger,
            cfg: Arc::clone(&self.cfg),
            ctl: self.ctl(&spec.session_id),
            anchor: None,
            cmd_listener: None,
            egress_proxy,
            destroyed: false,
        };

        let ready = tokio::select! {
            r = tokio::time::timeout(self.cfg.spawn_timeout, ready_rx) => match r {
                Ok(Ok(())) => Ok(()),
                Ok(Err(_)) => Err(SandboxError::StartFailed("init exited before READY".into())),
                Err(_) => Err(SandboxError::Timeout(self.cfg.spawn_timeout)),
            },
            status = handle.child.wait() => Err(SandboxError::StartFailed(format!(
                "sandbox exited early: {}", status.map_or_else(|e| e.to_string(), |s| s.to_string())
            ))),
        };
        let deadline = tokio::time::Instant::now() + self.cfg.spawn_timeout;
        let ready = match ready {
            Ok(()) => {
                self.attach_anchor(&mut handle, spec.size, recorder, deadline)
                    .await
            }
            Err(e) => Err(e),
        };
        if let Err(e) = ready {
            handle.destroy().await.ok();
            return Err(e);
        }
        handle.cgroup = self.query_cgroup(&handle.unit).await;
        if handle.cgroup.is_none() {
            warn!(unit = %handle.unit, "could not resolve cgroup path; stats unavailable");
        }
        info!(unit = %handle.unit, "sandbox ready");
        Ok(handle)
    }

    /// Attaches the anchor client and waits (bounded, backoff) until the bridge
    /// plugin answers.
    async fn attach_anchor(
        &self,
        handle: &mut SandboxHandle,
        size: crate::anchor::TermSize,
        recorder: Option<Arc<CastRecorder>>,
        deadline: tokio::time::Instant,
    ) -> Result<()> {
        let zellij = self.cfg.zellij_bin.clone();
        let paths = handle.paths.clone();
        let id = handle.session_id.clone();
        let has_recorder = recorder.is_some();
        let anchor = tokio::task::spawn_blocking(move || {
            AnchorClient::spawn(&zellij, &paths, &id, size, recorder)
        })
        .await
        .map_err(|e| SandboxError::StartFailed(format!("anchor task: {e}")))??;
        let anchor = Arc::new(anchor);
        let mut anchor_rx = anchor.subscribe();
        if has_recorder {
            handle.cmd_listener = spawn_cmd_listener(&handle.paths.cmd_socket(), &anchor);
        }
        handle.anchor = Some(anchor);

        // Wait briefly for the anchor client's first PTY frame so the bridge
        // plugin is already attached before we send `pipe`.
        let _ = tokio::time::timeout(Duration::from_secs(2), anchor_rx.recv()).await;

        let mut backoff = Duration::from_millis(50);
        loop {
            match tokio::time::timeout(Duration::from_secs(2), handle.ctl.ping()).await {
                Ok(Ok(protocol::bridge::BridgeResponse::Ok { .. })) => return Ok(()),
                Ok(Ok(other)) => debug!(?other, "bridge not ready"),
                Ok(Err(e)) => debug!("bridge not ready: {e}"),
                Err(_) => debug!("bridge ping timed out, retrying"),
            }
            if tokio::time::Instant::now() + backoff > deadline {
                return Err(SandboxError::Timeout(self.cfg.spawn_timeout));
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_millis(500));
        }
    }

    async fn query_cgroup(&self, unit: &str) -> Option<PathBuf> {
        let mut cmd = Command::new(&self.cfg.systemctl);
        cmd.args(["--user", "show", "--property=ControlGroup", "--value", unit]);
        let out = run_bounded(cmd, None, self.cfg.ctl_timeout, 4096)
            .await
            .ok()?;
        cgroup::fs_path(&String::from_utf8_lossy(&out.stdout))
    }
}

/// Forwards sandbox stdout/stderr to `tracing`, line-capped. Signals READY.
async fn forward_logs(
    id: SessionId,
    stdout: Option<impl AsyncRead + Unpin>,
    stderr: Option<impl AsyncRead + Unpin>,
    ready: tokio::sync::oneshot::Sender<()>,
) {
    let mut ready = Some(ready);
    let out = async {
        let Some(s) = stdout else { return };
        let mut lines = BufReader::new(s).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if line.trim() == READY_LINE {
                if let Some(tx) = ready.take() {
                    let _ = tx.send(());
                }
            } else {
                debug!(session_id = %id, "sandbox stdout: {}", truncate(&line));
            }
        }
    };
    let err = async {
        let Some(s) = stderr else { return };
        let mut lines = BufReader::new(s).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            info!(session_id = %id, "sandbox: {}", truncate(&line));
        }
    };
    tokio::join!(out, err);
}

fn truncate(s: &str) -> &str {
    if s.len() <= LOG_LINE_CAP {
        return s;
    }
    let mut end = LOG_LINE_CAP;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn spawn_cmd_listener(
    sock_path: &std::path::Path,
    anchor: &Arc<AnchorClient>,
) -> Option<JoinHandle<()>> {
    let _ = std::fs::remove_file(sock_path);
    let sock = match UnixDatagram::bind(sock_path) {
        Ok(s) => s,
        Err(e) => {
            warn!(path = %sock_path.display(), "failed to bind shell cmd socket (continuing without shell markers): {e}");
            return None;
        }
    };
    let _ = std::fs::set_permissions(sock_path, std::fs::Permissions::from_mode(0o600));
    let anchor = Arc::clone(anchor);
    Some(tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        loop {
            match sock.recv(&mut buf).await {
                Ok(0) => {}
                Ok(n) => {
                    let cmd = String::from_utf8_lossy(&buf[..n]);
                    anchor.record_shell_command(&cmd);
                }
                Err(e) => {
                    debug!("shell cmd socket closed: {e}");
                    break;
                }
            }
        }
    }))
}

/// A running sandbox. Owned by exactly one session actor.
#[derive(Debug)]
pub struct SandboxHandle {
    pub session_id: SessionId,
    pub paths: SessionPaths,
    pub unit: String,
    cgroup: Option<PathBuf>,
    child: Child,
    logger: JoinHandle<()>,
    cfg: Arc<RunnerConfig>,
    ctl: ZellijCtl,
    anchor: Option<Arc<AnchorClient>>,
    cmd_listener: Option<JoinHandle<()>>,
    egress_proxy: Option<EgressProxyHandle>,
    destroyed: bool,
}

impl SandboxHandle {
    pub fn ctl(&self) -> &ZellijCtl {
        &self.ctl
    }

    /// Hot-updates the host egress proxy policy for subsequent new connections.
    pub fn update_egress_policy(&self, policy: &protocol::EgressPolicy) -> Result<()> {
        let proxy = self.egress_proxy.as_ref().ok_or_else(|| {
            SandboxError::Config("session does not run in restricted_egress mode".into())
        })?;
        proxy.update_policy(policy)
    }

    /// The persistent PTY client (Web terminal stream source).
    pub fn anchor(&self) -> Option<&AnchorClient> {
        self.anchor.as_deref()
    }

    /// Shared handle to the persistent PTY client.
    pub fn anchor_arc(&self) -> Option<Arc<AnchorClient>> {
        self.anchor.clone()
    }

    pub fn cgroup_path(&self) -> Option<&std::path::Path> {
        self.cgroup.as_deref()
    }

    pub async fn stats(&self) -> Result<CgroupStats> {
        let cg = self
            .cgroup
            .as_deref()
            .ok_or_else(|| SandboxError::Config("cgroup path unknown".into()))?;
        cgroup::read_stats(cg).await
    }

    /// Resolves when the sandbox exits on its own. Cancel-safe.
    pub async fn wait_exit(&mut self) -> std::io::Result<ExitStatus> {
        self.child.wait().await
    }

    /// Tears down the whole process tree and removes session directories.
    /// Idempotent; every step is bounded by a timeout.
    #[tracing::instrument(skip_all, fields(session_id = %self.session_id))]
    pub async fn destroy(&mut self) -> Result<()> {
        if self.destroyed {
            return Ok(());
        }
        let grace = self.cfg.ctl_timeout;
        if let Some(anchor) = self.anchor.take() {
            anchor.kill();
        }
        let mut killed = false;
        if let Some(cg) = &self.cgroup {
            match cgroup::kill(cg).await {
                Ok(()) => killed = true,
                Err(e) => warn!("cgroup.kill failed: {e}"),
            }
        }
        if !killed {
            let mut cmd = Command::new(&self.cfg.systemctl);
            cmd.args(["--user", "kill", "--signal=SIGKILL", &self.unit]);
            if let Err(e) = run_bounded(cmd, None, grace, 4096).await {
                debug!("systemctl kill: {e}");
            }
        }
        if tokio::time::timeout(grace, self.child.wait())
            .await
            .is_err()
        {
            warn!("sandbox did not exit after cgroup kill; killing bwrap");
            let _ = self.child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
        }
        if let Some(listener) = self.cmd_listener.take() {
            listener.abort();
        }
        if let Some(proxy) = self.egress_proxy.take() {
            proxy.shutdown().await;
        }
        self.logger.abort();
        files::cleanup(&self.paths).await?;
        self.destroyed = true;
        info!("sandbox destroyed");
        Ok(())
    }
}

impl Drop for SandboxHandle {
    fn drop(&mut self) {
        // Drop must not block: the child is SIGKILLed via kill_on_drop; directory
        // cleanup is left to the owner / startup reconciliation.
        if let Some(listener) = self.cmd_listener.take() {
            listener.abort();
        }
        drop(self.egress_proxy.take());
        self.logger.abort();
        if !self.destroyed {
            warn!(session_id = %self.session_id, "SandboxHandle dropped without destroy()");
        }
    }
}
