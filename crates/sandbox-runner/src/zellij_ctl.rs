//! Host-side zellij CLI client scoped to one session's private socket dir.
//!
//! Every call: bounded by a global FIFO [`Semaphore`] (fairness across
//! sessions), a hard timeout, and a stdout cap (O(1) memory per call).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use protocol::bridge::{BridgeResponse, ScrollbackRequest, WriteRequest, op};
use protocol::{PaneId, SessionId};
use serde::Serialize;
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::paths::{PLUGIN_ALIAS, SessionPaths};
use crate::process::run_bounded;
use crate::{Result, SandboxError};

/// Max stdout accepted from a single CLI call (2000 lines * wide panes + JSON).
const STDOUT_CAP: u64 = 8 * 1024 * 1024;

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
}
