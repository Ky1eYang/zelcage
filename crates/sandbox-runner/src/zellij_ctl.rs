//! Host-side zellij CLI client scoped to one session's private socket dir.
//!
//! Every call: bounded by a global FIFO [`Semaphore`] (fairness across
//! sessions), a hard timeout, and a stdout cap (O(1) memory per call).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use protocol::bridge::{BridgeResponse, ScrollbackRequest, WriteRequest, op};
use protocol::{PaneId, SessionId};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::Semaphore;

use crate::paths::{PLUGIN_ALIAS, SessionPaths};
use crate::process::run_bounded;
use crate::{Result, SandboxError};

/// Max stdout accepted from a single CLI call (2000 lines * wide panes + JSON).
const STDOUT_CAP: u64 = 8 * 1024 * 1024;
/// Hard cap on a single JSON line from `zellij subscribe` (O(1) memory).
const SUBSCRIBE_LINE_CAP: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ZellijCtl {
    zellij_bin: PathBuf,
    socket_dir: PathBuf,
    home_dir: PathBuf,
    session: SessionId,
    timeout: Duration,
    permits: Arc<Semaphore>,
}

impl ZellijCtl {
    pub fn new(
        zellij_bin: PathBuf,
        paths: &SessionPaths,
        session: SessionId,
        timeout: Duration,
        permits: Arc<Semaphore>,
    ) -> Self {
        Self {
            zellij_bin,
            socket_dir: paths.socket_dir.clone(),
            home_dir: paths.home_dir.clone(),
            session,
            timeout,
            permits,
        }
    }

    fn base(&self) -> Command {
        let mut c = Command::new(&self.zellij_bin);
        // zellij >= 0.46 maps session names to socket ids through a session
        // index stored under the cache dir; share the sandbox's view of it.
        c.env("ZELLIJ_SOCKET_DIR", &self.socket_dir)
            .env("HOME", &self.home_dir)
            .env("XDG_CACHE_HOME", self.home_dir.join(".cache"))
            .env("XDG_CONFIG_HOME", self.home_dir.join(".config"))
            .env("XDG_DATA_HOME", self.home_dir.join(".local/share"))
            // Never let an outer zellij session hijack the target.
            .env_remove("ZELLIJ")
            .env_remove("ZELLIJ_SESSION_NAME")
            .env_remove("ZELLIJ_PANE_ID")
            .arg("--session")
            .arg(self.session.as_str());
        c
    }

    async fn run(&self, cmd: Command, stdin: Option<Vec<u8>>) -> Result<Vec<u8>> {
        // CONCURRENCY: the permit is acquired before spawning and released when
        // the child is reaped; no lock is held across the await besides it.
        let _permit = tokio::time::timeout(self.timeout, self.permits.acquire())
            .await
            .map_err(|_| SandboxError::Timeout(self.timeout))?
            .map_err(|_| SandboxError::Config("ctl semaphore closed".into()))?;
        Ok(run_bounded(cmd, stdin, self.timeout, STDOUT_CAP)
            .await?
            .stdout)
    }

    /// Sends one request to the bridge plugin and decodes its single-line reply.
    pub async fn bridge<T: Serialize>(&self, name: &str, payload: &T) -> Result<BridgeResponse> {
        let body =
            serde_json::to_string(payload).map_err(|e| SandboxError::Protocol(e.to_string()))?;
        let mut cmd = self.base();
        cmd.args(["pipe", "--plugin", PLUGIN_ALIAS, "--name", name, "--"])
            .arg(body);
        let out = self.run(cmd, None).await?;
        let line = out
            .split(|b| *b == b'\n')
            .find(|l| !l.is_empty())
            .ok_or_else(|| SandboxError::Protocol("empty reply from bridge plugin".into()))?;
        serde_json::from_slice(line).map_err(|e| SandboxError::Protocol(e.to_string()))
    }

    pub async fn ping(&self) -> Result<BridgeResponse> {
        self.bridge(op::PING, &serde_json::json!({})).await
    }

    pub async fn topology(&self) -> Result<BridgeResponse> {
        self.bridge(op::TOPOLOGY, &serde_json::json!({})).await
    }

    pub async fn write(&self, req: &WriteRequest) -> Result<BridgeResponse> {
        self.bridge(op::WRITE, req).await
    }

    pub async fn scrollback(&self, req: &ScrollbackRequest) -> Result<BridgeResponse> {
        self.bridge(op::SCROLLBACK, req).await
    }

    /// Fallback read path: `zellij action dump-screen --pane-id` (focus-free).
    pub async fn dump_screen(&self, pane: PaneId, full: bool, ansi: bool) -> Result<String> {
        let mut cmd = self.base();
        cmd.args(["action", "dump-screen", "--pane-id"])
            .arg(format!("terminal_{}", pane.0));
        if full {
            cmd.arg("--full");
        }
        if ansi {
            cmd.arg("--ansi");
        }
        let out = self.run(cmd, None).await?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Low-frequency layout actions (`zellij action ...`). `args` are passed as
    /// an argv array — never through a shell.
    pub async fn action<I, S>(&self, args: I) -> Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        let mut cmd = self.base();
        cmd.arg("action").args(args);
        let out = self.run(cmd, None).await?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Opens a read-only streaming subscription to a pane's render updates
    /// (`zellij subscribe --pane-id terminal_<id> --format json`).
    ///
    /// Callers must bound concurrent subscriptions per session and drop the
    /// returned handle promptly on completion/cancel (`kill_on_drop(true)`).
    pub fn subscribe_pane(&self, pane: PaneId) -> Result<PaneSubscription> {
        let mut cmd = self.base();
        cmd.args([
            "subscribe",
            "--pane-id",
            &format!("terminal_{}", pane.0),
            "--format",
            "json",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
        let mut child = cmd.spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| SandboxError::StartFailed("subscribe stdout not captured".into()))?;
        Ok(PaneSubscription {
            _child: child,
            reader: BufReader::new(stdout),
            buf: Vec::with_capacity(4096),
        })
    }

    /// Startup reconciliation: stops any leftover `zelcage-*.scope` systemd
    /// units and removes orphan `sockets/*`, `homes/*`, and `net/*` directories under
    /// `state_root`. Safe to run once before accepting new sessions.
    pub async fn reconcile_orphan_dirs(state_root: &Path, systemctl: &Path) -> Result<()> {
        for sub in ["sockets", "homes", "net"] {
            let dir = state_root.join(sub);
            let mut entries = match tokio::fs::read_dir(&dir).await {
                Ok(rd) => rd,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            while let Some(entry) = entries.next_entry().await? {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if sub == "sockets" && SessionId::parse(&name_str).is_ok() {
                    let unit = format!("zelcage-{name_str}.scope");
                    let mut cmd = Command::new(systemctl);
                    cmd.args(["--user", "kill", "--signal=SIGKILL", &unit]);
                    let _ = run_bounded(cmd, None, Duration::from_secs(3), 4096).await;
                }
                let path = entry.path();
                match tokio::fs::remove_dir_all(&path).await {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(())
    }
}

/// Event decoded from one JSON line emitted by `zellij subscribe --format json`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum PaneRenderEvent {
    PaneUpdate {
        #[serde(default)]
        is_initial: bool,
        #[serde(default)]
        viewport: Vec<String>,
        #[serde(default)]
        scrollback: Option<Vec<String>>,
    },
    PaneClosed {},
    #[serde(other)]
    Other,
}

/// Streaming handle to `zellij subscribe`. Dropping it kills the child.
#[derive(Debug)]
pub struct PaneSubscription {
    _child: Child,
    reader: BufReader<ChildStdout>,
    buf: Vec<u8>,
}

impl PaneSubscription {
    /// Reads the next render event line (bounded to [`SUBSCRIBE_LINE_CAP`]).
    ///
    /// Cancel-safe? `read_until` on a `BufReader` is NOT strictly cancel-safe
    /// across arbitrary `tokio::select!` branches unless the same buffer isn't
    /// discarded mid-line — wait: `tokio::io::AsyncBufReadExt::read_until`
    /// appends into `self.buf`, so if cancelled mid-line the partial bytes stay
    /// in `self.buf` and the next call resumes cleanly! Bounded by
    /// `SUBSCRIBE_LINE_CAP`.
    pub async fn next_update(&mut self) -> Result<Option<PaneRenderEvent>> {
        loop {
            self.buf.clear();
            let n = (&mut self.reader)
                .take(SUBSCRIBE_LINE_CAP as u64)
                .read_until(b'\n', &mut self.buf)
                .await?;
            if n == 0 {
                return Ok(None);
            }
            if n >= SUBSCRIBE_LINE_CAP && !self.buf.ends_with(b"\n") {
                // Discard rest of oversized line to stay O(1) memory.
                let mut discard = [0u8; 4096];
                loop {
                    let available = self.reader.fill_buf().await?;
                    if available.is_empty() {
                        break;
                    }
                    if let Some(pos) = available.iter().position(|b| *b == b'\n') {
                        self.reader.consume(pos + 1);
                        break;
                    }
                    let len = available.len().min(discard.len());
                    discard[..len].copy_from_slice(&available[..len]);
                    self.reader.consume(len);
                }
                continue;
            }
            let line = self.buf.trim_ascii();
            if line.is_empty() {
                continue;
            }
            let ev: PaneRenderEvent = serde_json::from_slice(line)
                .map_err(|e| SandboxError::Protocol(format!("subscribe json: {e}")))?;
            return Ok(Some(ev));
        }
    }
}
