//! Linux sandbox for headless Zellij servers.
//!
//! One session = one `systemd-run --user --scope` unit (cgroup v2 limits)
//! = one `bwrap` namespace set = one Landlock-restricted
//! `zelcage-sandbox-init` = one Zellij server with a private socket dir.
//!
//! ```text
//! gateway ─spawn→ systemd-run --scope ─exec→ bwrap ─→ zelcage-sandbox-init (subreaper, Landlock)
//!                                                         └─ zellij attach --create-background
//!                                                              └─ zellij server (daemon, reparented to init)
//! gateway ─PTY→ zellij attach   (anchor client: keeps the bridge plugin resident, pins viewport size)
//! ```

pub mod anchor;
pub mod cgroup;
pub mod config;
pub mod egress;
pub mod files;
pub mod init_bin;
pub mod landlock_rules;
pub mod paths;
pub mod process;
pub mod pty_enc;
pub mod recorder;
pub mod runner;
pub mod spec;
pub mod transcoder;
pub mod zellij_ctl;

pub use anchor::{AnchorClient, TermSize};
pub use cgroup::CgroupStats;
pub use config::RunnerConfig;
pub use paths::SessionPaths;
pub use recorder::{CastRecorder, CastRecorderConfig, CastStats, DEFAULT_MAX_RECORDING_BYTES};
pub use runner::{SandboxHandle, SandboxRunner};
pub use spec::SandboxSpec;
pub use zellij_ctl::ZellijCtl;

/// Errors produced by the sandbox runner.
#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("invalid workspace: {0}")]
    InvalidWorkspace(String),
    #[error("configuration error: {0}")]
    Config(String),
    #[error("sandbox failed to start: {0}")]
    StartFailed(String),
    #[error("operation timed out after {0:?}")]
    Timeout(std::time::Duration),
    #[error("command `{cmd}` failed ({status}): {stderr}")]
    CommandFailed {
        cmd: String,
        status: String,
        stderr: String,
    },
    #[error("bridge protocol error: {0}")]
    Protocol(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T, E = SandboxError> = std::result::Result<T, E>;
