//! Session lifecycle manager, supervisor actor, and tool execution.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use protocol::bridge::{
    BridgeData, BridgeErrorCode, BridgeResponse, ScrollbackRequest, WriteRequest,
};
use protocol::tools::{
    ActionInput, ActionOp, CreateSessionInput, Direction, ImageFormat as ToolImageFormat,
    RunCommandInput, ScreenshotInput, SendInputInput, SnapshotInput, Theme, WaitForInput,
};
use protocol::{
    DEFAULT_DENY_CIDRS, DEFAULT_ENCODING, EgressPolicy, GifExportRequest, IpCidr, MAX_DENY_CIDRS,
    NetworkDefaultsView, NetworkMode, PaneId, RecordingStatus, RecordingSummary, SandboxPolicy,
    SessionId, SessionNetworkView, SnapshotData, TabId, Topology, UpdateNetworkDefaultsInput,
    UpdateSessionNetworkInput, ValidationError, WaitConfig, WaitMode, normalize_encoding_label,
};
use regex::Regex;
use sandbox_runner::spec::resolve_workspace;
use sandbox_runner::zellij_ctl::ZellijCtl;
use sandbox_runner::{
    CastRecorder, CastRecorderConfig, CgroupStats, SandboxError, SandboxHandle, SandboxRunner,
    SandboxSpec, TermSize,
};
use serde::Serialize;
use term_render::ImageFormat as RenderImageFormat;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{debug, info, warn};

use crate::db::{PersistedRecording, PersistedSession, SessionDb};
use crate::keys;
use crate::recording::{ExportError, ExportedGif, GifExportPool};
use crate::registry::{Registry, SessionCmd, SessionEntry, SessionRuntime, SessionState};
use crate::render_pool::{RenderPool, RenderPoolError};
use crate::wait::{PaneFrame, PaneStream, WaitError, ZellijPaneStream, run_wait};

const STATS_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(15);
const INITIAL_FRAME_TIMEOUT: Duration = Duration::from_secs(5);
const CMD_QUEUE_CAP: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    #[error("{0}")]
    BadRequest(String),
    #[error("session not found")]
    NotFound,
    #[error("pane {0} not found")]
    PaneNotFound(PaneId),
    #[error("session is closing")]
    Closing,
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    NotImplemented(String),
    #[error("timed out waiting for session operation")]
    Timeout,
    #[error("internal sandbox error: {0}")]
    Internal(String),
}

impl From<ExportError> for GatewayError {
    fn from(e: ExportError) -> Self {
        match e {
            ExportError::Unavailable => Self::NotImplemented(e.to_string()),
            ExportError::BadRequest(m) => Self::BadRequest(m),
            ExportError::NotFound => Self::NotFound,
            ExportError::Timeout => Self::Timeout,
            ExportError::OutputTooLarge => Self::BadRequest(e.to_string()),
            ExportError::Failed(m) => Self::Internal(m),
        }
    }
}

impl From<ValidationError> for GatewayError {
    fn from(e: ValidationError) -> Self {
        Self::BadRequest(e.to_string())
    }
}

impl From<WaitError> for GatewayError {
    fn from(e: WaitError) -> Self {
        match e {
            WaitError::InvalidConfig(m) | WaitError::InvalidRegex(m) => Self::BadRequest(m),
            WaitError::Stream(m) => Self::Internal(m),
        }
    }
}

impl From<RenderPoolError> for GatewayError {
    fn from(e: RenderPoolError) -> Self {
        match e {
            RenderPoolError::Timeout => Self::Timeout,
            RenderPoolError::Render(re) => Self::BadRequest(re.to_string()),
            RenderPoolError::Closed | RenderPoolError::Join(_) => Self::Internal(e.to_string()),
        }
    }
}

impl From<SandboxError> for GatewayError {
    fn from(e: SandboxError) -> Self {
        match e {
            // Avoid leaking host paths in external errors while giving actionable reasons.
            SandboxError::InvalidWorkspace(msg) => {
                Self::BadRequest(format!("invalid workspace: {msg}"))
            }
            SandboxError::Timeout(_) => Self::Timeout,
            SandboxError::CommandFailed { status, stderr, .. } => Self::Internal(format!(
                "zellij command failed ({status}): {}",
                stderr.trim()
            )),
            SandboxError::Config(_)
            | SandboxError::StartFailed(_)
            | SandboxError::Protocol(_)
            | SandboxError::Io(_) => Self::Internal("sandbox operation failed".into()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CreateSessionResult {
    pub session_id: SessionId,
    pub tab_id: TabId,
    pub pane_id: PaneId,
    pub workspace: String,
    pub network_mode: NetworkMode,
    pub topology: Topology,
}

#[derive(Debug, Clone, Serialize)]
pub struct CloseSessionResult {
    pub session_id: SessionId,
    pub closed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScreenshotResult {
    pub session_id: SessionId,
    pub tab_id: Option<TabId>,
    pub pane_id: PaneId,
    pub format: String,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub data_base64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_preview: Option<String>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActionResult {
    pub session_id: SessionId,
    pub op: ActionOp,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<TabId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<PaneId>,
}

/// Host-level egress defaults and ceiling policy applied when creating sessions.
#[derive(Debug, Clone)]
pub struct GatewayEgressConfig {
    pub default_network_mode: NetworkMode,
    pub allow_public_internet: bool,
    pub allowed_loopback_ports: Option<Vec<u16>>,
    pub extra_deny_cidrs: Vec<String>,
    pub gateway_listen_port: Option<u16>,
    /// Runtime-only in-memory default `restricted_egress` overrides set via `/api/settings/network`.
    pub runtime_default_egress: Option<EgressPolicy>,
}

impl Default for GatewayEgressConfig {
    fn default() -> Self {
        Self {
            default_network_mode: NetworkMode::Host,
            allow_public_internet: true,
            allowed_loopback_ports: None,
            extra_deny_cidrs: Vec::new(),
            gateway_listen_port: None,
            runtime_default_egress: None,
        }
    }
}

/// Runtime (in-memory) gateway default sandbox environment (extra RO `PATH` dirs & RW shared output dir).
#[derive(Debug, Clone)]
pub struct GatewayEnvironmentConfig {
    pub extra_paths: Vec<String>,
    pub shared_dir_enabled: bool,
    pub shared_dir: PathBuf,
}

impl GatewayEnvironmentConfig {
    pub fn from_workspace_root(workspace_root: &Path) -> Self {
        Self {
            extra_paths: Vec::new(),
            shared_dir_enabled: false,
            shared_dir: workspace_root.join("shared"),
        }
    }
}

/// Central coordinator owning the sandbox runner, registry, DB, render pool,
/// and tracked background actor tasks.
#[derive(Debug, Clone)]
pub struct SessionManager {
    pub runner: SandboxRunner,
    pub db: SessionDb,
    pub registry: Arc<Registry>,
    pub render_pool: RenderPool,
    pub gif_pool: GifExportPool,
    pub egress_config: Arc<RwLock<GatewayEgressConfig>>,
    pub env_config: Arc<RwLock<GatewayEnvironmentConfig>>,
    pub default_encoding: String,
    pub tracker: TaskTracker,
    pub shutdown: CancellationToken,
}

impl SessionManager {
    pub fn new(
        runner: SandboxRunner,
        db: SessionDb,
        registry: Arc<Registry>,
        render_pool: RenderPool,
        tracker: TaskTracker,
        shutdown: CancellationToken,
    ) -> Self {
        let gif_pool = GifExportPool::from_runner_config(runner.config());
        let env_cfg =
            GatewayEnvironmentConfig::from_workspace_root(&runner.config().workspace_root);
        Self {
            runner,
            db,
            registry,
            render_pool,
            gif_pool,
            egress_config: Arc::new(RwLock::new(GatewayEgressConfig::default())),
            env_config: Arc::new(RwLock::new(env_cfg)),
            default_encoding: DEFAULT_ENCODING.to_owned(),
            tracker,
            shutdown,
        }
    }

    #[must_use]
    pub fn with_egress_config(self, cfg: GatewayEgressConfig) -> Self {
        if let Ok(mut guard) = self.egress_config.write() {
            *guard = cfg;
        }
        self
    }

    #[must_use]
    pub fn with_environment_config(self, cfg: GatewayEnvironmentConfig) -> Self {
        if let Ok(mut guard) = self.env_config.write() {
            *guard = cfg;
        }
        self
    }

    #[must_use]
    pub fn with_default_encoding(mut self, encoding: String) -> Self {
        self.default_encoding = encoding;
        self
    }

    fn egress_config_snapshot(&self) -> GatewayEgressConfig {
        self.egress_config
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn env_config_snapshot(&self) -> GatewayEnvironmentConfig {
        self.env_config.read().map_or_else(
            |_| GatewayEnvironmentConfig::from_workspace_root(&self.runner.config().workspace_root),
            |g| g.clone(),
        )
    }

    /// Returns the active runtime (in-memory) sandbox environment defaults.
    pub fn environment_defaults_view(&self) -> protocol::EnvironmentDefaultsView {
        let cfg = self.env_config_snapshot();
        protocol::EnvironmentDefaultsView {
            extra_paths: cfg.extra_paths,
            shared_dir_enabled: cfg.shared_dir_enabled,
            shared_dir: cfg.shared_dir.to_string_lossy().into_owned(),
            shared_dir_mount: sandbox_runner::paths::SANDBOX_SHARED.to_owned(),
        }
    }

    /// Validates and updates runtime (in-memory) sandbox environment defaults (resets on restart).
    pub async fn update_environment_defaults(
        &self,
        input: &protocol::UpdateEnvironmentDefaultsInput,
    ) -> Result<protocol::EnvironmentDefaultsView, GatewayError> {
        input.validate()?;
        let (canonical_paths, _) =
            sandbox_runner::spec::resolve_extra_paths(self.runner.config(), &input.extra_paths)
                .await
                .map_err(|e| GatewayError::BadRequest(e.to_string()))?;
        let current_env = self.env_config_snapshot();
        let shared_dir = match input.shared_dir.as_deref() {
            Some(raw) if raw.trim().is_empty() => {
                self.runner.config().workspace_root.join("shared")
            }
            Some(raw) => sandbox_runner::spec::resolve_shared_dir(self.runner.config(), Some(raw))
                .await
                .map_err(|e| GatewayError::BadRequest(e.to_string()))?,
            None if input.shared_dir_enabled => {
                let existing = current_env.shared_dir.to_string_lossy();
                sandbox_runner::spec::resolve_shared_dir(
                    self.runner.config(),
                    Some(existing.as_ref()),
                )
                .await
                .map_err(|e| GatewayError::BadRequest(e.to_string()))?
            }
            None => current_env.shared_dir,
        };
        let normalized_paths: Vec<String> = canonical_paths
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        {
            let mut guard = self
                .env_config
                .write()
                .map_err(|_| GatewayError::Internal("env config lock poisoned".into()))?;
            guard.extra_paths = normalized_paths;
            guard.shared_dir_enabled = input.shared_dir_enabled;
            guard.shared_dir = shared_dir;
        }
        Ok(self.environment_defaults_view())
    }

    pub fn default_network_mode(&self) -> NetworkMode {
        self.egress_config_snapshot().default_network_mode
    }

    pub fn default_encoding(&self) -> &str {
        &self.default_encoding
    }

    /// Returns the active runtime (in-memory) gateway network defaults and immutable guardrails.
    pub fn network_defaults_view(&self) -> NetworkDefaultsView {
        let cfg = self.egress_config_snapshot();
        let egress_policy = effective_defaults_egress(&cfg);
        NetworkDefaultsView {
            default_network_mode: cfg.default_network_mode,
            egress_policy,
            builtin_deny_cidrs: DEFAULT_DENY_CIDRS.iter().map(|s| (*s).to_owned()).collect(),
            host_protected_ips: sandbox_runner::egress::discover_host_protected_cidrs(),
            protected_gateway_port: cfg.gateway_listen_port,
        }
    }

    /// Updates in-memory default network policy for subsequent new sessions (never persisted to SQLite).
    pub fn update_network_defaults(
        &self,
        input: &UpdateNetworkDefaultsInput,
    ) -> Result<NetworkDefaultsView, GatewayError> {
        input.validate()?;
        let cfg = self.egress_config_snapshot();
        let normalized = normalize_egress_policy_against_ceiling(&input.egress_policy, &cfg)?;
        {
            let mut guard = self
                .egress_config
                .write()
                .map_err(|_| GatewayError::Internal("egress config lock poisoned".into()))?;
            guard.default_network_mode = input.default_network_mode;
            guard.runtime_default_egress = Some(normalized);
        }
        Ok(self.network_defaults_view())
    }

    /// Startup reconciliation: marks stale DB rows closed and removes leftover
    /// systemd scopes / runtime dirs from an unclean shutdown.
    pub async fn reconcile_on_startup(&self) {
        let now = unix_ms();
        match self.db.close_all_stale(now).await {
            Ok(n) if n > 0 => warn!(closed = n, "marked stale sessions closed on startup"),
            Ok(_) => {}
            Err(e) => warn!("failed to reconcile DB stale sessions: {e}"),
        }
        match self.db.reconcile_stale_recordings(now).await {
            Ok(stale) => {
                for (id, path) in stale {
                    if let Ok(meta) = tokio::fs::metadata(&path).await {
                        let _ = self.db.update_recording_size(&id, meta.len()).await;
                    }
                }
            }
            Err(e) => warn!("failed to reconcile stale recordings: {e}"),
        }
        let cfg = self.runner.config();
        if let Err(e) = ZellijCtl::reconcile_orphan_dirs(&cfg.state_root, &cfg.systemctl).await {
            warn!("failed to reconcile orphan sandbox dirs: {e}");
        }
    }

    pub fn lookup(&self, id: &SessionId) -> Result<Arc<SessionEntry>, GatewayError> {
        self.registry.get(id).ok_or(GatewayError::NotFound)
    }

    fn require_running(&self, id: &SessionId) -> Result<Arc<SessionRuntime>, GatewayError> {
        let entry = self.lookup(id)?;
        if entry.current_state() == SessionState::Closing {
            return Err(GatewayError::Closing);
        }
        entry
            .runtime
            .clone()
            .ok_or_else(|| GatewayError::Internal("session runtime missing".into()))
    }

    #[tracing::instrument(skip_all)]
    pub async fn create_session(
        &self,
        input: CreateSessionInput,
    ) -> Result<CreateSessionResult, GatewayError> {
        self.create_session_with_policy_mode(input, false).await
    }

    /// Creates a sandbox session for external MCP callers, enforcing the active
    /// runtime network ceiling (`default_network_mode`, `allow_public_internet`, and `deny_cidrs`).
    #[tracing::instrument(skip_all)]
    pub async fn create_session_mcp(
        &self,
        input: CreateSessionInput,
    ) -> Result<CreateSessionResult, GatewayError> {
        self.create_session_with_policy_mode(input, true).await
    }

    #[allow(clippy::too_many_lines)]
    async fn create_session_with_policy_mode(
        &self,
        input: CreateSessionInput,
        enforce_runtime_ceiling: bool,
    ) -> Result<CreateSessionResult, GatewayError> {
        input.validate()?;
        let egress_cfg = self.egress_config_snapshot();
        let effective_policy = if enforce_runtime_ceiling {
            resolve_mcp_session_policy(&input.sandbox_policy, &egress_cfg)?
        } else {
            resolve_session_policy(&input.sandbox_policy, &egress_cfg)?
        };
        let network_mode = effective_policy.effective_network_mode();
        let initial_egress_policy = effective_policy.egress_policy.clone();
        let encoding = match input.encoding.as_deref() {
            Some(raw) => normalize_encoding_label(raw)?.to_owned(),
            None => self.default_encoding.clone(),
        };
        let session_id = SessionId::parse(&uuid::Uuid::now_v7().simple().to_string())
            .map_err(|e| GatewayError::Internal(e.to_string()))?;
        let workspace_path = self.resolve_create_workspace(&input, &session_id).await?;
        let workspace_str = workspace_path.to_string_lossy().into_owned();
        let env_cfg = self.env_config_snapshot();
        if enforce_runtime_ceiling
            && input.sandbox_policy.shared_dir_enabled == Some(true)
            && !env_cfg.shared_dir_enabled
        {
            return Err(GatewayError::BadRequest(
                "MCP callers cannot enable shared_dir when disabled by gateway environment defaults"
                    .into(),
            ));
        }
        let raw_extra_paths = input
            .sandbox_policy
            .extra_paths
            .as_deref()
            .unwrap_or(&env_cfg.extra_paths);
        let (extra_path_entries, extra_ro_mounts) =
            sandbox_runner::spec::resolve_extra_paths(self.runner.config(), raw_extra_paths)
                .await
                .map_err(|e| GatewayError::BadRequest(e.to_string()))?;
        if enforce_runtime_ceiling && input.sandbox_policy.extra_paths.is_some() {
            for entry in &extra_path_entries {
                let entry_str = entry.to_string_lossy();
                if !env_cfg
                    .extra_paths
                    .iter()
                    .any(|allowed| allowed == entry_str.as_ref())
                {
                    return Err(GatewayError::BadRequest(
                        "MCP extra_paths must be a subset of gateway-configured environment defaults"
                            .into(),
                    ));
                }
            }
        }
        let use_shared = input
            .sandbox_policy
            .shared_dir_enabled
            .unwrap_or(env_cfg.shared_dir_enabled);
        let shared_dir = if use_shared {
            let raw_shared = env_cfg.shared_dir.to_string_lossy();
            Some(
                sandbox_runner::spec::resolve_shared_dir(
                    self.runner.config(),
                    Some(raw_shared.as_ref()),
                )
                .await
                .map_err(|e| GatewayError::BadRequest(e.to_string()))?,
            )
        } else {
            None
        };
        let created_ms = unix_ms();

        self.db
            .insert_session(&PersistedSession {
                session_id: session_id.clone(),
                name: input.name.clone(),
                workspace: workspace_str.clone(),
                initial_cols: input.initial_cols,
                initial_rows: input.initial_rows,
                state: SessionState::Starting,
                created_at_ms: created_ms,
            })
            .await
            .map_err(|e| GatewayError::Internal(format!("db insert: {e}")))?;

        let recorder = self.start_session_recorder(&session_id, &input).await;

        let spec = SandboxSpec {
            session_id: session_id.clone(),
            workspace: workspace_path,
            policy: effective_policy,
            size: TermSize {
                cols: input.initial_cols,
                rows: input.initial_rows,
            },
            encoding,
            extra_path_entries,
            extra_ro_mounts,
            shared_dir,
        };
        let mut handle = match self
            .runner
            .spawn_with_recorder(spec, recorder.clone())
            .await
        {
            Ok(h) => h,
            Err(e) => {
                cleanup_aborted_recorder(recorder.as_ref()).await;
                let _ = self.db.mark_closed(&session_id, unix_ms()).await;
                return Err(e.into());
            }
        };

        let Some(anchor) = handle.anchor_arc() else {
            let _ = handle.destroy().await;
            cleanup_aborted_recorder(recorder.as_ref()).await;
            let _ = self.db.mark_closed(&session_id, unix_ms()).await;
            return Err(GatewayError::Internal("anchor client not attached".into()));
        };
        let ctl = handle.ctl().clone();

        if let Err(e) = self.db.set_state(&session_id, SessionState::Running).await {
            let _ = handle.destroy().await;
            cleanup_aborted_recorder(recorder.as_ref()).await;
            let _ = self.db.mark_closed(&session_id, unix_ms()).await;
            return Err(GatewayError::Internal(format!("db update: {e}")));
        }

        if let Some(rec) = &recorder {
            self.persist_initial_recording(
                &session_id,
                input.name.as_deref(),
                &workspace_str,
                input.initial_cols,
                input.initial_rows,
                created_ms,
                rec,
            )
            .await;
        }

        let (state_tx, state_rx) = watch::channel(SessionState::Running);
        let (stats_tx, stats_rx) = watch::channel(handle.stats().await.ok());
        let (egress_tx, egress_rx) = watch::channel(initial_egress_policy);
        let (cmd_tx, cmd_rx) = mpsc::channel(CMD_QUEUE_CAP);

        let entry = SessionEntry {
            session_id: session_id.clone(),
            name: input.name,
            workspace: workspace_str.clone(),
            initial_cols: input.initial_cols,
            initial_rows: input.initial_rows,
            network_mode,
            created_at_ms: u64::try_from(created_ms).unwrap_or(0),
            state: RwLock::new(SessionState::Running),
            runtime: Some(Arc::new(SessionRuntime {
                ctl: ctl.clone(),
                anchor,
                state_rx,
                stats_rx,
                egress_rx,
                wait_permits: SessionEntry::new_wait_semaphore(),
                cmd_tx,
            })),
        };
        self.registry
            .insert(entry)
            .map_err(|e| GatewayError::Internal(e.to_string()))?;

        // Spawn 1 supervisor actor per session (owns `SandboxHandle`).
        self.tracker.spawn(run_session_actor(ActorCtx {
            session_id: session_id.clone(),
            handle,
            cmd_rx,
            state_tx,
            stats_tx,
            egress_tx,
            db: self.db.clone(),
            registry: Arc::clone(&self.registry),
            shutdown: self.shutdown.clone(),
        }));

        let topology = self.get_topology(&session_id).await?;
        let (tab_id, pane_id) = topology
            .tabs
            .first()
            .and_then(|t| t.panes.first().map(|p| (t.tab_id, p.pane_id)))
            .ok_or_else(|| {
                GatewayError::Internal("session started with no terminal pane".into())
            })?;

        info!(%session_id, %tab_id, %pane_id, ?network_mode, workspace = %workspace_str, "session created");
        Ok(CreateSessionResult {
            session_id,
            tab_id,
            pane_id,
            workspace: workspace_str,
            network_mode,
            topology,
        })
    }

    async fn start_session_recorder(
        &self,
        session_id: &SessionId,
        input: &CreateSessionInput,
    ) -> Option<Arc<CastRecorder>> {
        if !input.record {
            return None;
        }
        let cfg = self.runner.config();
        let cast_path = cfg
            .recordings_dir
            .join(format!("{}.cast", session_id.as_str()));
        let rec_cfg = CastRecorderConfig {
            session_id: session_id.clone(),
            path: cast_path,
            initial_cols: input.initial_cols,
            initial_rows: input.initial_rows,
            idle_time_limit: Some(2.0),
            max_bytes: cfg.max_recording_bytes,
            title: input.name.clone(),
        };
        match tokio::task::spawn_blocking(move || CastRecorder::start(rec_cfg)).await {
            Ok(Ok(rec)) => Some(Arc::new(rec)),
            Ok(Err(e)) => {
                warn!(%session_id, "failed to start cast recorder (continuing without recording): {e}");
                None
            }
            Err(e) => {
                warn!(%session_id, "cast recorder join error: {e}");
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn persist_initial_recording(
        &self,
        session_id: &SessionId,
        name: Option<&str>,
        workspace: &str,
        initial_cols: u16,
        initial_rows: u16,
        created_ms: i64,
        rec: &CastRecorder,
    ) {
        let stats = rec.stats();
        let row = PersistedRecording {
            session_id: session_id.clone(),
            name: name.map(str::to_owned),
            workspace: workspace.to_owned(),
            cast_path: rec.path().to_string_lossy().into_owned(),
            status: RecordingStatus::Recording,
            initial_cols,
            initial_rows,
            max_cols: stats.max_cols,
            max_rows: stats.max_rows,
            size_bytes: stats.bytes_written,
            duration_ms: stats.duration_ms,
            created_at_ms: u64::try_from(created_ms).unwrap_or(0),
            ended_at_ms: None,
        };
        if let Err(e) = self.db.insert_recording(&row).await {
            warn!(%session_id, "failed to persist recording metadata: {e}");
        }
    }

    async fn resolve_create_workspace(
        &self,
        input: &CreateSessionInput,
        session_id: &SessionId,
    ) -> Result<std::path::PathBuf, GatewayError> {
        let raw_workspace = input
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || default_session_workspace_rel(input.name.as_deref(), session_id),
                str::to_owned,
            );
        Ok(resolve_workspace(self.runner.config(), &raw_workspace).await?)
    }

    #[tracing::instrument(skip_all, fields(session_id = %id))]
    pub async fn close_session(&self, id: &SessionId) -> Result<CloseSessionResult, GatewayError> {
        let Some(entry) = self.registry.get(id) else {
            return Err(GatewayError::NotFound);
        };
        let Some(rt) = &entry.runtime else {
            return Err(GatewayError::Internal("session runtime missing".into()));
        };
        let (tx, rx) = oneshot::channel();
        if rt.cmd_tx.send(SessionCmd::Close(tx)).await.is_ok() {
            match tokio::time::timeout(CLOSE_TIMEOUT, rx).await {
                Ok(Ok(Ok(())) | Err(_)) => {}
                Ok(Ok(Err(e))) => return Err(GatewayError::Internal(e)),
                Err(_) => return Err(GatewayError::Timeout),
            }
        }
        Ok(CloseSessionResult {
            session_id: id.clone(),
            closed: true,
        })
    }

    pub async fn get_topology(&self, id: &SessionId) -> Result<Topology, GatewayError> {
        let rt = self.require_running(id)?;
        let resp = rt.ctl.topology().await?;
        match decode_bridge(resp)? {
            BridgeData::Topology(t) => Ok(t),
            other => Err(GatewayError::Internal(format!(
                "unexpected topology reply: {other:?}"
            ))),
        }
    }

    /// Strictly read-only: never resizes, never moves focus.
    pub async fn snapshot(&self, input: SnapshotInput) -> Result<SnapshotData, GatewayError> {
        input.validate()?;
        let rt = self.require_running(&input.target.session_id)?;
        let topo = self.get_topology(&input.target.session_id).await?;
        let (tab_id, cols, rows) = find_pane(&topo, input.target.pane_id)?;

        if input.include_ansi {
            let full = input.lines.is_some();
            let raw = rt.ctl.dump_screen(input.target.pane_id, full, true).await?;
            let text = trim_lines(&raw, input.lines);
            return Ok(SnapshotData {
                session_id: input.target.session_id,
                tab_id: Some(tab_id),
                pane_id: input.target.pane_id,
                cols,
                rows,
                cursor: None,
                text,
                wait_status: None,
                elapsed_ms: None,
                exit_code: None,
            });
        }

        let resp = rt
            .ctl
            .scrollback(&ScrollbackRequest {
                pane_id: input.target.pane_id,
                full: input.lines.is_some(),
                max_lines: input.lines,
            })
            .await?;
        match decode_bridge(resp)? {
            BridgeData::Scrollback {
                cols: sb_cols,
                rows: sb_rows,
                above,
                viewport,
                cursor,
                ..
            } => {
                let mut combined = above;
                let mut vp = viewport;
                while vp.last().is_some_and(|l| l.trim_end().is_empty()) {
                    vp.pop();
                }
                combined.extend(vp);
                if let Some(limit) = input.lines {
                    let lim = limit as usize;
                    if combined.len() > lim {
                        combined.drain(..combined.len() - lim);
                    }
                }
                let text = combined
                    .into_iter()
                    .map(|l| l.trim_end().to_owned())
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(SnapshotData {
                    session_id: input.target.session_id,
                    tab_id: Some(tab_id),
                    pane_id: input.target.pane_id,
                    cols: if sb_cols > 0 { sb_cols } else { cols },
                    rows: if sb_rows > 0 { sb_rows } else { rows },
                    cursor,
                    text,
                    wait_status: None,
                    elapsed_ms: None,
                    exit_code: None,
                })
            }
            other => Err(GatewayError::Internal(format!(
                "unexpected scrollback reply: {other:?}"
            ))),
        }
    }

    /// Strictly read-only screenshot: never resizes, never moves focus.
    pub async fn screenshot(
        &self,
        input: ScreenshotInput,
    ) -> Result<ScreenshotResult, GatewayError> {
        let started = Instant::now();
        let rt = self.require_running(&input.target.session_id)?;
        let topo = self.get_topology(&input.target.session_id).await?;
        let (tab_id, cols, rows) = find_pane(&topo, input.target.pane_id)?;

        let dumped = rt
            .ctl
            .dump_screen(input.target.pane_id, false, true)
            .await?;
        let ansi = normalize_crlf(&dumped);
        let fmt = match input.format {
            ToolImageFormat::Png => RenderImageFormat::Png,
            ToolImageFormat::Webp => RenderImageFormat::Webp,
        };
        let dark = matches!(input.theme, Theme::Dark);
        let rendered = self
            .render_pool
            .render(ansi, cols, rows, fmt, dark, input.include_text_preview)
            .await?;

        let (fmt_name, mime) = match input.format {
            ToolImageFormat::Png => ("png", "image/png"),
            ToolImageFormat::Webp => ("webp", "image/webp"),
        };
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(ScreenshotResult {
            session_id: input.target.session_id,
            tab_id: Some(tab_id),
            pane_id: input.target.pane_id,
            format: fmt_name.to_owned(),
            mime_type: mime.to_owned(),
            width: rendered.width,
            height: rendered.height,
            data_base64: BASE64.encode(&rendered.bytes),
            text_preview: rendered.text_preview.map(|t| t.text),
            elapsed_ms,
        })
    }

    pub async fn send_input(&self, input: SendInputInput) -> Result<SnapshotData, GatewayError> {
        input.validate()?;
        let key_bytes = if input.keys.is_empty() {
            None
        } else {
            Some(keys::encode_keys(&input.keys).map_err(GatewayError::BadRequest)?)
        };
        let wait_cfg = input.wait.unwrap_or_default();
        wait_cfg.validate()?;

        if let Ok(rt) = self.require_running(&input.target.session_id) {
            let pid = input.target.pane_id.0;
            let text_part = input
                .text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let keys_part =
                (!input.keys.is_empty()).then(|| format!("keys: {}", input.keys.join(" ")));
            let label = match (text_part, keys_part) {
                (Some(t), Some(k)) => format!("[mcp:send_input p{pid}] {t} · {k}"),
                (Some(t), None) => format!("[mcp:send_input p{pid}] {t}"),
                (None, Some(k)) => format!("[mcp:send_input p{pid}] {k}"),
                (None, None) => format!("[mcp:send_input p{pid}]"),
            };
            rt.anchor.record_marker(&label);
        }

        self.write_and_wait(
            &input.target.session_id,
            input.target.pane_id,
            input.text,
            key_bytes,
            &wait_cfg,
        )
        .await
    }

    pub async fn run_command(&self, input: RunCommandInput) -> Result<SnapshotData, GatewayError> {
        input.validate()?;
        let wait_cfg = input.wait.unwrap_or_default();
        wait_cfg.validate()?;

        if let Ok(rt) = self.require_running(&input.target.session_id) {
            rt.anchor
                .record_mcp_command(input.target.pane_id.0, &input.command);
        }

        let (payload, nonce) = if input.capture_exit_code {
            let n = &uuid::Uuid::now_v7().simple().to_string()[..8];
            let cmd = input.command.trim_end_matches(['\r', '\n']);
            (
                format!("{cmd}; printf '\\n__ZC_EC_{n}_%d__\\n' $?\n"),
                Some(n.to_owned()),
            )
        } else {
            (format!("{}\n", input.command), None)
        };

        let mut snap = self
            .write_and_wait(
                &input.target.session_id,
                input.target.pane_id,
                Some(payload),
                None,
                &wait_cfg,
            )
            .await?;

        if let Some(n) = nonce {
            let (cleaned, code) = extract_exit_code(&snap.text, &n);
            snap.text = cleaned;
            snap.exit_code = code;
        }
        Ok(snap)
    }

    pub async fn wait_for(&self, input: WaitForInput) -> Result<SnapshotData, GatewayError> {
        input.wait.validate()?;
        let rt = self.require_running(&input.target.session_id)?;
        let topo = self.get_topology(&input.target.session_id).await?;
        let _ = find_pane(&topo, input.target.pane_id)?;

        let started = Instant::now();
        let outcome = {
            let _permit = acquire_wait_permit(&rt.wait_permits, input.wait.timeout_ms).await?;
            let stream = needs_stream(&input.wait)
                .then(|| rt.ctl.subscribe_pane(input.target.pane_id))
                .transpose()?
                .map(ZellijPaneStream::new);
            run_wait(&input.wait, stream, true, started).await?
        };

        let mut snap = self
            .snapshot(SnapshotInput {
                target: input.target,
                lines: None,
                include_ansi: false,
            })
            .await?;
        snap.wait_status = Some(outcome.status);
        snap.elapsed_ms = Some(outcome.elapsed_ms);
        Ok(snap)
    }

    pub async fn action(&self, input: ActionInput) -> Result<ActionResult, GatewayError> {
        input.validate()?;
        let rt = self.require_running(&input.session_id)?;
        let sticky_new_pane_name = if matches!(input.op, ActionOp::NewPane) {
            input.name.clone()
        } else {
            None
        };
        let args = build_action_args(&input)?;
        let out = rt.ctl.action(&args).await?;
        let trimmed = out.trim();
        let pane_id = match input.op {
            ActionOp::NewPane => parse_terminal_pane_id(trimmed),
            _ => input.pane_id,
        };
        // Lock the title via `rename-pane` so shell OSC title updates do not clobber it.
        if let (Some(pid), Some(label)) = (pane_id, sticky_new_pane_name) {
            let rename_args = vec![
                "rename-pane".to_owned(),
                "--pane-id".to_owned(),
                format!("terminal_{}", pid.0),
                label,
            ];
            let _ = rt.ctl.action(&rename_args).await;
        }
        let tab_id = match input.op {
            ActionOp::NewTab => trimmed.parse::<u32>().ok().map(TabId),
            _ => input.tab_id,
        };
        let marker = match (pane_id, tab_id) {
            (Some(pid), _) => format!("[mcp:action:{:?} p{}]", input.op, pid.0),
            (None, Some(tid)) => format!("[mcp:action:{:?} t{}]", input.op, tid.0),
            (None, None) => format!("[mcp:action:{:?}]", input.op),
        };
        rt.anchor.record_marker(&marker);
        Ok(ActionResult {
            session_id: input.session_id,
            op: input.op,
            ok: true,
            tab_id,
            pane_id,
        })
    }

    async fn write_and_wait(
        &self,
        session_id: &SessionId,
        pane_id: PaneId,
        text: Option<String>,
        bytes: Option<Vec<u8>>,
        wait_cfg: &WaitConfig,
    ) -> Result<SnapshotData, GatewayError> {
        let rt = self.require_running(session_id)?;
        let _wait_permit = acquire_wait_permit(&rt.wait_permits, wait_cfg.timeout_ms).await?;

        // Subscribe BEFORE writing so no output between write and wait is missed.
        let pre_stream = if needs_stream(wait_cfg) {
            let mut sub = rt.ctl.subscribe_pane(pane_id)?;
            let first = tokio::time::timeout(INITIAL_FRAME_TIMEOUT, sub.next_update())
                .await
                .ok()
                .and_then(Result::ok)
                .flatten();
            let initial_frame = first.map(|ev| match ev {
                sandbox_runner::zellij_ctl::PaneRenderEvent::PaneUpdate {
                    is_initial,
                    viewport,
                    ..
                } => PaneFrame {
                    lines: viewport,
                    is_initial,
                    closed: false,
                },
                sandbox_runner::zellij_ctl::PaneRenderEvent::PaneClosed {} => PaneFrame {
                    lines: Vec::new(),
                    is_initial: false,
                    closed: true,
                },
                sandbox_runner::zellij_ctl::PaneRenderEvent::Other => PaneFrame {
                    lines: Vec::new(),
                    is_initial: true,
                    closed: false,
                },
            });
            Some(PreloadedPaneStream {
                initial: initial_frame,
                inner: ZellijPaneStream::new(sub),
            })
        } else {
            None
        };

        let started = Instant::now();
        let resp = rt
            .ctl
            .write(&WriteRequest {
                pane_id,
                text,
                bytes,
            })
            .await?;
        let _ = decode_bridge(resp)?;

        let outcome = run_wait(wait_cfg, pre_stream, false, started).await?;
        let mut snap = self
            .snapshot(SnapshotInput {
                target: protocol::tools::PaneRef {
                    session_id: session_id.clone(),
                    tab_id: None,
                    pane_id,
                },
                lines: None,
                include_ansi: false,
            })
            .await?;
        snap.wait_status = Some(outcome.status);
        snap.elapsed_ms = Some(outcome.elapsed_ms);
        Ok(snap)
    }

    /// Keyset-paginated recordings list (newest first), overlaying live atomic
    /// stats for still-running sessions. O(log N + limit).
    pub async fn list_recordings(
        &self,
        before: Option<&SessionId>,
        limit: usize,
    ) -> Result<Vec<RecordingSummary>, GatewayError> {
        let rows = self
            .db
            .list_recordings_page(before, limit)
            .await
            .map_err(|e| GatewayError::Internal(format!("db list recordings: {e}")))?;
        Ok(rows
            .into_iter()
            .map(|r| self.overlay_live_recording(r.to_summary()))
            .collect())
    }

    /// Fetches a single recording summary + its `.cast` path on disk.
    pub async fn get_recording(
        &self,
        id: &SessionId,
    ) -> Result<(RecordingSummary, std::path::PathBuf), GatewayError> {
        let row = self
            .db
            .get_recording(id)
            .await
            .map_err(|e| GatewayError::Internal(format!("db get recording: {e}")))?
            .ok_or(GatewayError::NotFound)?;
        let path = std::path::PathBuf::from(&row.cast_path);
        let summary = self.overlay_live_recording(row.to_summary());
        Ok((summary, path))
    }

    /// Flushes a live recording (bounded) before serving `.cast` or exporting GIF.
    pub async fn flush_recording_if_active(&self, id: &SessionId) {
        let rec = self.registry.get(id).and_then(|e| {
            e.runtime
                .as_ref()
                .and_then(|rt| rt.anchor.recorder().cloned())
        });
        if let Some(rec) = rec {
            let _ = tokio::task::spawn_blocking(move || {
                rec.flush_blocking(Duration::from_millis(500));
            })
            .await;
        }
    }

    /// Exports a recording to GIF via `agg` using fixed max-canvas dimensions.
    pub async fn export_recording_gif(
        &self,
        id: &SessionId,
        req: GifExportRequest,
    ) -> Result<ExportedGif, GatewayError> {
        let (_, path) = self.get_recording(id).await?;
        self.flush_recording_if_active(id).await;
        Ok(self.gif_pool.export_gif(path, req).await?)
    }

    /// Deletes a completed recording's DB row and `.cast` file. Refuses while active.
    pub async fn delete_recording(&self, id: &SessionId) -> Result<(), GatewayError> {
        if self.registry.get(id).is_some() {
            return Err(GatewayError::Conflict(
                "cannot delete recording while session is still running".into(),
            ));
        }
        let Some(cast_path) = self
            .db
            .delete_recording(id)
            .await
            .map_err(|e| GatewayError::Internal(format!("db delete recording: {e}")))?
        else {
            return Err(GatewayError::NotFound);
        };
        let _ = tokio::fs::remove_file(&cast_path).await;
        Ok(())
    }

    fn overlay_live_recording(&self, mut summary: RecordingSummary) -> RecordingSummary {
        if let Some(entry) = self.registry.get(&summary.session_id)
            && let Some(rt) = &entry.runtime
            && let Some(rec) = rt.anchor.recorder()
        {
            let st = rec.stats();
            summary.max_cols = summary.max_cols.max(st.max_cols);
            summary.max_rows = summary.max_rows.max(st.max_rows);
            summary.size_bytes = st.bytes_written;
            summary.duration_ms = st.duration_ms;
            summary.truncated = st.truncated;
            summary.status = if st.failed {
                RecordingStatus::Failed
            } else if st.truncated {
                RecordingStatus::Truncated
            } else {
                RecordingStatus::Recording
            };
        }
        summary
    }

    /// Returns a session's network mode, editability, and current policy (for `restricted_egress`).
    pub fn get_session_network(&self, id: &SessionId) -> Result<SessionNetworkView, GatewayError> {
        let entry = self.lookup(id)?;
        let cfg = self.egress_config_snapshot();
        let mutable = matches!(entry.network_mode, NetworkMode::RestrictedEgress)
            && entry.current_state() != SessionState::Closing;
        let egress_policy = entry
            .current_egress_policy()
            .filter(|_| matches!(entry.network_mode, NetworkMode::RestrictedEgress))
            .map(strip_builtin_deny_cidrs);
        Ok(SessionNetworkView {
            session_id: id.clone(),
            network_mode: entry.network_mode,
            mutable,
            egress_policy,
            builtin_deny_cidrs: DEFAULT_DENY_CIDRS.iter().map(|s| (*s).to_owned()).collect(),
            host_protected_ips: sandbox_runner::egress::discover_host_protected_cidrs(),
            protected_gateway_port: cfg.gateway_listen_port,
        })
    }

    /// Hot-updates `EgressPolicy` on an existing `restricted_egress` session for subsequent new connections.
    pub async fn update_session_network(
        &self,
        id: &SessionId,
        input: &UpdateSessionNetworkInput,
    ) -> Result<SessionNetworkView, GatewayError> {
        input.validate()?;
        let entry = self.lookup(id)?;
        if entry.current_state() == SessionState::Closing {
            return Err(GatewayError::Closing);
        }
        if entry.network_mode != NetworkMode::RestrictedEgress {
            return Err(GatewayError::Conflict(
                "network policy hot-update is only supported for restricted_egress sessions; network_mode cannot be changed after session creation"
                    .into(),
            ));
        }
        let rt = entry
            .runtime
            .clone()
            .ok_or_else(|| GatewayError::Internal("session runtime missing".into()))?;
        let cfg = self.egress_config_snapshot();
        let normalized = normalize_egress_policy_against_ceiling(&input.egress_policy, &cfg)?;
        let full_policy = compile_full_egress_policy(&normalized, &cfg)?;

        let (reply_tx, reply_rx) = oneshot::channel();
        tokio::time::timeout(
            Duration::from_secs(5),
            rt.cmd_tx.send(SessionCmd::UpdateEgress {
                policy: full_policy,
                reply: reply_tx,
            }),
        )
        .await
        .map_err(|_| GatewayError::Timeout)?
        .map_err(|_| GatewayError::Closing)?;

        match tokio::time::timeout(Duration::from_secs(5), reply_rx).await {
            Ok(Ok(Ok(()))) => self.get_session_network(id),
            Ok(Ok(Err(msg))) => Err(GatewayError::BadRequest(msg)),
            Ok(Err(_)) => Err(GatewayError::Closing),
            Err(_) => Err(GatewayError::Timeout),
        }
    }
}

struct ActorCtx {
    session_id: SessionId,
    handle: SandboxHandle,
    cmd_rx: mpsc::Receiver<SessionCmd>,
    state_tx: watch::Sender<SessionState>,
    stats_tx: watch::Sender<Option<CgroupStats>>,
    egress_tx: watch::Sender<Option<EgressPolicy>>,
    db: SessionDb,
    registry: Arc<Registry>,
    shutdown: CancellationToken,
}

async fn run_session_actor(mut ctx: ActorCtx) {
    let mut ticker = tokio::time::interval(STATS_SAMPLE_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut close_reply: Option<oneshot::Sender<Result<(), String>>> = None;

    loop {
        tokio::select! {
            biased;
            () = ctx.shutdown.cancelled() => {
                debug!(session_id = %ctx.session_id, "gateway shutting down; destroying sandbox");
                break;
            }
            cmd = ctx.cmd_rx.recv() => {
                match cmd {
                    Some(SessionCmd::Close(reply)) => {
                        close_reply = Some(reply);
                        break;
                    }
                    Some(SessionCmd::UpdateEgress { policy, reply }) => {
                        let res = ctx.handle.update_egress_policy(&policy).map_err(|e| e.to_string());
                        if res.is_ok() {
                            ctx.egress_tx.send_replace(Some(policy));
                        }
                        let _ = reply.send(res);
                    }
                    None => break,
                }
            }
            status = ctx.handle.wait_exit() => {
                warn!(session_id = %ctx.session_id, ?status, "sandbox exited unexpectedly");
                break;
            }
            _ = ticker.tick() => {
                if let Ok(stats) = ctx.handle.stats().await {
                    let _ = ctx.stats_tx.send(Some(stats));
                }
            }
        }
    }

    let _ = ctx.state_tx.send(SessionState::Closing);
    let _ = ctx
        .db
        .set_state(&ctx.session_id, SessionState::Closing)
        .await;
    let recorder = ctx.handle.anchor().and_then(|a| a.recorder().cloned());
    let destroy_res = ctx.handle.destroy().await.map_err(|e| e.to_string());
    let closed_ms = unix_ms();
    if let Some(rec) = recorder {
        let rec_finish = Arc::clone(&rec);
        let _ = tokio::task::spawn_blocking(move || {
            rec_finish.finish_blocking(Duration::from_secs(2));
        })
        .await;
        let st = rec.stats();
        let status = if st.failed {
            RecordingStatus::Failed
        } else if st.truncated {
            RecordingStatus::Truncated
        } else {
            RecordingStatus::Completed
        };
        let _ = ctx
            .db
            .finalize_recording(
                &ctx.session_id,
                status,
                st.max_cols,
                st.max_rows,
                st.bytes_written,
                st.duration_ms,
                closed_ms,
            )
            .await;
    }
    let _ = ctx.db.mark_closed(&ctx.session_id, closed_ms).await;
    ctx.registry.remove(&ctx.session_id);
    if let Some(reply) = close_reply {
        let _ = reply.send(destroy_res);
    }
}

struct PreloadedPaneStream {
    initial: Option<PaneFrame>,
    inner: ZellijPaneStream,
}

impl PaneStream for PreloadedPaneStream {
    async fn next_frame(&mut self) -> Result<Option<PaneFrame>, WaitError> {
        if let Some(frame) = self.initial.take() {
            return Ok(Some(frame));
        }
        self.inner.next_frame().await
    }
}

const fn needs_stream(cfg: &WaitConfig) -> bool {
    matches!(cfg.mode, WaitMode::Idle | WaitMode::Regex)
}

async fn acquire_wait_permit(
    sem: &Arc<Semaphore>,
    timeout_ms: u32,
) -> Result<tokio::sync::OwnedSemaphorePermit, GatewayError> {
    let dur = Duration::from_millis(u64::from(timeout_ms));
    tokio::time::timeout(dur, Arc::clone(sem).acquire_owned())
        .await
        .map_err(|_| GatewayError::Timeout)?
        .map_err(|_| GatewayError::Closing)
}

fn decode_bridge(resp: BridgeResponse) -> Result<BridgeData, GatewayError> {
    match resp {
        BridgeResponse::Ok { data } => Ok(data),
        BridgeResponse::Error {
            code: BridgeErrorCode::PaneNotFound,
            message,
        } => {
            let id = message
                .split_whitespace()
                .find_map(|w| w.parse::<u32>().ok())
                .map_or(PaneId(0), PaneId);
            Err(GatewayError::PaneNotFound(id))
        }
        BridgeResponse::Error {
            code: BridgeErrorCode::BadRequest | BridgeErrorCode::PayloadTooLarge,
            message,
        } => Err(GatewayError::BadRequest(message)),
        BridgeResponse::Error { message, .. } => Err(GatewayError::Internal(message)),
    }
}

fn find_pane(topo: &Topology, pane_id: PaneId) -> Result<(TabId, u16, u16), GatewayError> {
    for tab in &topo.tabs {
        if let Some(p) = tab.panes.iter().find(|p| p.pane_id == pane_id) {
            let cols = u16::try_from(p.geometry.cols).unwrap_or(120).max(1);
            let rows = u16::try_from(p.geometry.rows).unwrap_or(40).max(1);
            return Ok((tab.tab_id, cols, rows));
        }
    }
    Err(GatewayError::PaneNotFound(pane_id))
}

fn trim_lines(raw: &str, lines: Option<u32>) -> String {
    let mut v: Vec<&str> = raw.lines().map(str::trim_end).collect();
    while v.last().is_some_and(|l| l.is_empty()) {
        v.pop();
    }
    if let Some(lim) = lines {
        let lim = lim as usize;
        if v.len() > lim {
            v.drain(..v.len() - lim);
        }
    }
    v.join("\n")
}

fn normalize_crlf(raw: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 64);
    let mut prev = 0u8;
    for b in raw.bytes() {
        if b == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        out.push(b);
        prev = b;
    }
    out
}

fn parse_terminal_pane_id(s: &str) -> Option<PaneId> {
    let tail = s.strip_prefix("terminal_")?;
    tail.parse::<u32>().ok().map(PaneId)
}

fn extract_exit_code(text: &str, nonce: &str) -> (String, Option<i32>) {
    let pat = format!(r"(?m)^__ZC_EC_{nonce}_(-?\d+)__\r?\n?");
    let Ok(re) = Regex::new(&pat) else {
        return (text.to_owned(), None);
    };
    let mut code = None;
    for cap in re.captures_iter(text) {
        if let Some(m) = cap.get(1)
            && let Ok(v) = m.as_str().parse::<i32>()
        {
            code = Some(v);
        }
    }
    let cleaned = re.replace_all(text, "").trim_end().to_owned();
    (cleaned, code)
}

fn build_action_args(input: &ActionInput) -> Result<Vec<String>, GatewayError> {
    let mut args: Vec<String> = Vec::new();
    match input.op {
        ActionOp::NewPane => {
            args.push("new-pane".into());
            args.push("--no-focus".into());
            if let Some(tab) = input.tab_id {
                args.push("--tab-id".into());
                args.push(tab.0.to_string());
            }
            if let Some(dir) = input.direction {
                args.push("--direction".into());
                args.push(match dir {
                    Direction::Right => "right".into(),
                    Direction::Down => "down".into(),
                });
            }
            if let Some(name) = &input.name {
                args.push("--name".into());
                args.push(name.clone());
            }
        }
        ActionOp::ClosePane => {
            let pane = input
                .pane_id
                .ok_or_else(|| GatewayError::BadRequest("pane_id required".into()))?;
            args.extend([
                "close-pane".into(),
                "--pane-id".into(),
                format!("terminal_{}", pane.0),
            ]);
        }
        ActionOp::NewTab => {
            args.push("new-tab".into());
            if let Some(name) = &input.name {
                args.push("--name".into());
                args.push(name.clone());
            }
            if let Some(raw_layout) = input.layout.as_deref() {
                let kdl = expand_tab_layout(raw_layout)?;
                args.push("--layout-string".into());
                args.push(kdl);
            }
        }
        ActionOp::CloseTab => {
            let tab = input
                .tab_id
                .ok_or_else(|| GatewayError::BadRequest("tab_id required".into()))?;
            args.extend(["close-tab-by-id".into(), tab.0.to_string()]);
        }
        ActionOp::RenamePane => {
            let pane = input
                .pane_id
                .ok_or_else(|| GatewayError::BadRequest("pane_id required".into()))?;
            let name = input
                .name
                .as_ref()
                .ok_or_else(|| GatewayError::BadRequest("name required".into()))?;
            args.extend([
                "rename-pane".into(),
                "--pane-id".into(),
                format!("terminal_{}", pane.0),
                name.clone(),
            ]);
        }
        ActionOp::RenameTab => {
            let tab = input
                .tab_id
                .ok_or_else(|| GatewayError::BadRequest("tab_id required".into()))?;
            let name = input
                .name
                .as_ref()
                .ok_or_else(|| GatewayError::BadRequest("name required".into()))?;
            args.extend(["rename-tab-by-id".into(), tab.0.to_string(), name.clone()]);
        }
    }
    Ok(args)
}

fn expand_tab_layout(raw: &str) -> Result<String, GatewayError> {
    let trimmed = raw.trim();
    let body = match trimmed {
        "single" => "pane",
        "two_col" => {
            "pane split_direction=\"vertical\" {\n            pane\n            pane\n        }"
        }
        "left_right_stack" => {
            "pane split_direction=\"vertical\" {\n            pane\n            pane split_direction=\"horizontal\" {\n                pane\n                pane\n            }\n        }"
        }
        "grid_2x2" => {
            "pane split_direction=\"vertical\" {\n            pane split_direction=\"horizontal\" {\n                pane\n                pane\n            }\n            pane split_direction=\"horizontal\" {\n                pane\n                pane\n            }\n        }"
        }
        other if other.starts_with("layout") => return Ok(other.to_owned()),
        other => {
            return Err(GatewayError::BadRequest(format!(
                "unknown layout preset `{other}`; expected one of: single, two_col, left_right_stack, grid_2x2, or a KDL `layout {{ ... }}` string"
            )));
        }
    };
    Ok(format!(
        "layout {{\n    pane size=1 borderless=true {{\n        plugin location=\"zellij:tab-bar\"\n    }}\n    {body}\n    pane size=1 borderless=true {{\n        plugin location=\"zellij:status-bar\"\n    }}\n}}\n"
    ))
}

fn default_session_workspace_rel(name: Option<&str>, session_id: &SessionId) -> String {
    let short_id = &session_id.as_str()[..8];
    let Some(raw) = name.map(str::trim).filter(|s| !s.is_empty()) else {
        return session_id.as_str().to_owned();
    };
    let mut slug = String::with_capacity(32);
    let mut prev_dash = false;
    for ch in raw.chars() {
        if slug.len() >= 32 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch.is_whitespace()) && !slug.is_empty() && !prev_dash {
            slug.push(if ch == '_' { '_' } else { '-' });
            prev_dash = true;
        }
    }
    let slug = slug.trim_end_matches(['-', '_']);
    if slug.is_empty() {
        session_id.as_str().to_owned()
    } else {
        format!("{slug}-{short_id}")
    }
}

fn strip_builtin_deny_cidrs(mut policy: EgressPolicy) -> EgressPolicy {
    policy
        .deny_cidrs
        .retain(|c| !DEFAULT_DENY_CIDRS.contains(&c.as_str()));
    policy
}

fn effective_defaults_egress(cfg: &GatewayEgressConfig) -> EgressPolicy {
    if let Some(rt) = &cfg.runtime_default_egress {
        let mut custom = cfg.extra_deny_cidrs.clone();
        for cidr in &rt.deny_cidrs {
            if !DEFAULT_DENY_CIDRS.contains(&cidr.as_str()) && !custom.contains(cidr) {
                custom.push(cidr.clone());
            }
        }
        return EgressPolicy {
            allow_public_internet: cfg.allow_public_internet && rt.allow_public_internet,
            allow_loopback_ports: rt.allow_loopback_ports.clone(),
            deny_cidrs: custom,
        };
    }
    EgressPolicy {
        allow_public_internet: cfg.allow_public_internet,
        allow_loopback_ports: cfg.allowed_loopback_ports.clone().unwrap_or_default(),
        deny_cidrs: cfg.extra_deny_cidrs.clone(),
    }
}

fn normalize_egress_policy_against_ceiling(
    req: &EgressPolicy,
    cfg: &GatewayEgressConfig,
) -> Result<EgressPolicy, GatewayError> {
    req.validate()?;
    if req.allow_public_internet && !cfg.allow_public_internet {
        return Err(GatewayError::BadRequest(
            "public internet egress is disabled by gateway CLI policy ceiling".into(),
        ));
    }
    let mut ports = Vec::with_capacity(req.allow_loopback_ports.len());
    for &port in &req.allow_loopback_ports {
        if let Some(gw_port) = cfg.gateway_listen_port
            && port == gw_port
        {
            return Err(GatewayError::BadRequest(
                "gateway listen port cannot be exposed to sandbox loopback allowlist".into(),
            ));
        }
        if let Some(ceiling) = &cfg.allowed_loopback_ports
            && !ceiling.contains(&port)
        {
            return Err(GatewayError::BadRequest(format!(
                "loopback port {port} is outside gateway allowed loopback port ceiling"
            )));
        }
        if !ports.contains(&port) {
            ports.push(port);
        }
    }

    let mut custom_cidrs = Vec::new();
    for raw in cfg.extra_deny_cidrs.iter().chain(req.deny_cidrs.iter()) {
        IpCidr::parse(raw)?;
        if !DEFAULT_DENY_CIDRS.contains(&raw.as_str()) && !custom_cidrs.contains(raw) {
            if DEFAULT_DENY_CIDRS.len() + custom_cidrs.len() >= MAX_DENY_CIDRS {
                return Err(GatewayError::BadRequest(format!(
                    "combined deny_cidrs exceeds limit of {MAX_DENY_CIDRS}"
                )));
            }
            custom_cidrs.push(raw.clone());
        }
    }

    Ok(EgressPolicy {
        allow_public_internet: req.allow_public_internet,
        allow_loopback_ports: ports,
        deny_cidrs: custom_cidrs,
    })
}

fn compile_full_egress_policy(
    normalized: &EgressPolicy,
    cfg: &GatewayEgressConfig,
) -> Result<EgressPolicy, GatewayError> {
    let mut deny_cidrs = Vec::with_capacity(DEFAULT_DENY_CIDRS.len() + normalized.deny_cidrs.len());
    for raw in DEFAULT_DENY_CIDRS
        .iter()
        .map(|s| (*s).to_owned())
        .chain(cfg.extra_deny_cidrs.iter().cloned())
        .chain(normalized.deny_cidrs.iter().cloned())
    {
        IpCidr::parse(&raw)?;
        if !deny_cidrs.contains(&raw) {
            if deny_cidrs.len() >= MAX_DENY_CIDRS {
                return Err(GatewayError::BadRequest(format!(
                    "combined deny_cidrs exceeds limit of {MAX_DENY_CIDRS}"
                )));
            }
            deny_cidrs.push(raw);
        }
    }
    let egress = EgressPolicy {
        allow_public_internet: cfg.allow_public_internet && normalized.allow_public_internet,
        allow_loopback_ports: normalized.allow_loopback_ports.clone(),
        deny_cidrs,
    };
    egress.validate()?;
    Ok(egress)
}

const fn network_mode_rank(mode: NetworkMode) -> u8 {
    match mode {
        NetworkMode::Disabled => 0,
        NetworkMode::RestrictedEgress => 1,
        NetworkMode::Host => 2,
    }
}

const fn network_mode_str(mode: NetworkMode) -> &'static str {
    match mode {
        NetworkMode::Disabled => "disabled",
        NetworkMode::RestrictedEgress => "restricted_egress",
        NetworkMode::Host => "host",
    }
}

/// Resolves and tightens a requested [`SandboxPolicy`] against [`GatewayEgressConfig`].
pub fn resolve_session_policy(
    requested: &SandboxPolicy,
    cfg: &GatewayEgressConfig,
) -> Result<SandboxPolicy, GatewayError> {
    resolve_session_policy_inner(requested, cfg, false)
}

/// Resolves a [`SandboxPolicy`] for external MCP callers, rejecting modes or egress
/// options that are more permissive than the active runtime default policy.
pub fn resolve_mcp_session_policy(
    requested: &SandboxPolicy,
    cfg: &GatewayEgressConfig,
) -> Result<SandboxPolicy, GatewayError> {
    resolve_session_policy_inner(requested, cfg, true)
}

fn resolve_session_policy_inner(
    requested: &SandboxPolicy,
    cfg: &GatewayEgressConfig,
    enforce_runtime_ceiling: bool,
) -> Result<SandboxPolicy, GatewayError> {
    requested.validate()?;
    let mode = requested
        .network_mode
        .unwrap_or(if requested.network_enabled {
            cfg.default_network_mode
        } else {
            NetworkMode::Disabled
        });
    if enforce_runtime_ceiling
        && network_mode_rank(mode) > network_mode_rank(cfg.default_network_mode)
    {
        return Err(GatewayError::BadRequest(format!(
            "network_mode `{}` is disallowed while gateway runtime policy is `{}`",
            network_mode_str(mode),
            network_mode_str(cfg.default_network_mode)
        )));
    }
    let mut resolved = requested.clone();
    resolved.network_mode = Some(mode);
    if !matches!(mode, NetworkMode::RestrictedEgress) {
        resolved.network_enabled = matches!(mode, NetworkMode::Host);
        resolved.egress_policy = None;
        return Ok(resolved);
    }

    let defaults_fallback = effective_defaults_egress(cfg);
    let req_egress = requested
        .egress_policy
        .as_ref()
        .unwrap_or(&defaults_fallback);
    if enforce_runtime_ceiling
        && !defaults_fallback.allow_public_internet
        && req_egress.allow_public_internet
    {
        return Err(GatewayError::BadRequest(
            "public internet egress is disabled by gateway runtime network policy".into(),
        ));
    }
    let allow_public_internet = cfg.allow_public_internet && req_egress.allow_public_internet;

    let allow_loopback_ports = if let Some(ceiling) = &cfg.allowed_loopback_ports {
        for &port in &req_egress.allow_loopback_ports {
            if !ceiling.contains(&port) {
                return Err(GatewayError::BadRequest(format!(
                    "loopback port {port} is outside gateway allowed loopback port ceiling"
                )));
            }
        }
        req_egress.allow_loopback_ports.clone()
    } else {
        if let Some(gw_port) = cfg.gateway_listen_port
            && req_egress.allow_loopback_ports.contains(&gw_port)
        {
            return Err(GatewayError::BadRequest(
                "gateway listen port cannot be exposed to sandbox loopback allowlist".into(),
            ));
        }
        req_egress.allow_loopback_ports.clone()
    };

    let mut deny_cidrs: Vec<String> = Vec::new();
    for raw in DEFAULT_DENY_CIDRS
        .iter()
        .map(|s| (*s).to_owned())
        .chain(cfg.extra_deny_cidrs.iter().cloned())
        .chain(defaults_fallback.deny_cidrs.iter().cloned())
        .chain(req_egress.deny_cidrs.iter().cloned())
    {
        IpCidr::parse(&raw)?;
        if !deny_cidrs.contains(&raw) {
            if deny_cidrs.len() >= MAX_DENY_CIDRS {
                return Err(GatewayError::BadRequest(format!(
                    "combined deny_cidrs exceeds limit of {MAX_DENY_CIDRS}"
                )));
            }
            deny_cidrs.push(raw);
        }
    }

    let egress = EgressPolicy {
        allow_public_internet,
        allow_loopback_ports,
        deny_cidrs,
    };
    egress.validate()?;
    resolved.network_enabled = true;
    resolved.egress_policy = Some(egress);
    Ok(resolved)
}

fn unix_ms() -> i64 {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(ms).unwrap_or(i64::MAX)
}

async fn cleanup_aborted_recorder(recorder: Option<&Arc<CastRecorder>>) {
    if let Some(rec) = recorder {
        let rec_finish = Arc::clone(rec);
        let _ = tokio::task::spawn_blocking(move || {
            rec_finish.finish_blocking(Duration::from_secs(1));
        })
        .await;
        let _ = tokio::fs::remove_file(rec.path()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_tab_layout_presets_and_raw_kdl() {
        let kdl = expand_tab_layout("left_right_stack").unwrap();
        assert!(kdl.contains("zellij:tab-bar"));
        assert!(kdl.contains("zellij:status-bar"));
        assert!(kdl.contains("split_direction=\"vertical\""));
        assert!(kdl.contains("split_direction=\"horizontal\""));

        let raw = "layout { pane }";
        assert_eq!(expand_tab_layout(raw).unwrap(), raw);
        assert!(expand_tab_layout("unknown_preset").is_err());
    }

    #[test]
    fn parses_pane_id_and_exit_code() {
        assert_eq!(parse_terminal_pane_id("terminal_12"), Some(PaneId(12)));
        assert_eq!(parse_terminal_pane_id("plugin_1"), None);

        let (clean, code) = extract_exit_code("hello\n__ZC_EC_a1b2c3d4_42__\n$ ", "a1b2c3d4");
        assert_eq!(code, Some(42));
        assert_eq!(clean, "hello\n$");
    }

    #[test]
    fn crlf_normalization() {
        assert_eq!(normalize_crlf("a\nb\r\nc"), b"a\r\nb\r\nc");
    }

    #[test]
    fn resolves_session_egress_policy_inheritance_and_ceilings() {
        let cfg = GatewayEgressConfig {
            default_network_mode: NetworkMode::RestrictedEgress,
            allow_public_internet: false,
            allowed_loopback_ports: Some(vec![3000, 8080]),
            extra_deny_cidrs: vec!["203.0.113.0/24".into()],
            gateway_listen_port: Some(7681),
            runtime_default_egress: None,
        };

        // Omitted network_mode inherits gateway default RestrictedEgress and ceiling ports.
        let inherited = resolve_session_policy(&SandboxPolicy::default(), &cfg).unwrap();
        assert_eq!(inherited.network_mode, Some(NetworkMode::RestrictedEgress));
        let ep = inherited.egress_policy.unwrap();
        assert!(!ep.allow_public_internet);
        assert_eq!(ep.allow_loopback_ports, vec![3000, 8080]);
        assert!(ep.deny_cidrs.contains(&"203.0.113.0/24".into()));
        assert!(ep.deny_cidrs.contains(&"192.168.0.0/16".into()));

        // Legacy network_enabled = false still maps to Disabled.
        let legacy_off = resolve_session_policy(
            &SandboxPolicy {
                network_enabled: false,
                ..SandboxPolicy::default()
            },
            &cfg,
        )
        .unwrap();
        assert_eq!(legacy_off.network_mode, Some(NetworkMode::Disabled));
        assert!(legacy_off.egress_policy.is_none());

        // Requesting a loopback port outside gateway ceiling fails.
        let out_of_ceiling = SandboxPolicy {
            network_mode: Some(NetworkMode::RestrictedEgress),
            egress_policy: Some(EgressPolicy {
                allow_loopback_ports: vec![9999],
                ..EgressPolicy::default()
            }),
            ..SandboxPolicy::default()
        };
        assert!(resolve_session_policy(&out_of_ceiling, &cfg).is_err());

        // Requesting gateway listen port is rejected when no explicit ceiling overrides it.
        let unceilinged = GatewayEgressConfig {
            gateway_listen_port: Some(7681),
            ..GatewayEgressConfig::default()
        };
        let gw_port_req = SandboxPolicy {
            network_mode: Some(NetworkMode::RestrictedEgress),
            egress_policy: Some(EgressPolicy {
                allow_loopback_ports: vec![7681],
                ..EgressPolicy::default()
            }),
            ..SandboxPolicy::default()
        };
        assert!(resolve_session_policy(&gw_port_req, &unceilinged).is_err());
    }

    #[test]
    fn runtime_defaults_override_inheriting_sessions_without_creating_lockout_ceiling() {
        let mut cfg = GatewayEgressConfig {
            gateway_listen_port: Some(7681),
            ..GatewayEgressConfig::default()
        };
        cfg.default_network_mode = NetworkMode::RestrictedEgress;
        cfg.runtime_default_egress = Some(
            normalize_egress_policy_against_ceiling(
                &EgressPolicy {
                    allow_public_internet: false,
                    allow_loopback_ports: vec![3000],
                    deny_cidrs: vec!["203.0.113.0/24".into()],
                },
                &cfg,
            )
            .unwrap(),
        );

        let inherited = resolve_session_policy(&SandboxPolicy::default(), &cfg).unwrap();
        assert_eq!(inherited.network_mode, Some(NetworkMode::RestrictedEgress));
        let ep = inherited.egress_policy.unwrap();
        assert!(!ep.allow_public_internet);
        assert_eq!(ep.allow_loopback_ports, vec![3000]);
        assert!(ep.deny_cidrs.contains(&"203.0.113.0/24".into()));

        // Explicit session override is NOT blocked by runtime default loopback/public choices
        // (unless CLI imposed a ceiling), while gateway port remains protected.
        let explicit = resolve_session_policy(
            &SandboxPolicy {
                network_mode: Some(NetworkMode::RestrictedEgress),
                egress_policy: Some(EgressPolicy {
                    allow_public_internet: true,
                    allow_loopback_ports: vec![8080],
                    deny_cidrs: Vec::new(),
                }),
                ..SandboxPolicy::default()
            },
            &cfg,
        )
        .unwrap();
        let explicit_ep = explicit.egress_policy.unwrap();
        assert!(explicit_ep.allow_public_internet);
        assert_eq!(explicit_ep.allow_loopback_ports, vec![8080]);

        let gw_bad = EgressPolicy {
            allow_public_internet: true,
            allow_loopback_ports: vec![7681],
            deny_cidrs: Vec::new(),
        };
        assert!(normalize_egress_policy_against_ceiling(&gw_bad, &cfg).is_err());
    }

    #[test]
    fn mcp_policy_enforces_runtime_network_ceiling_and_merges_deny_cidrs() {
        let mut cfg = GatewayEgressConfig {
            gateway_listen_port: Some(7681),
            ..GatewayEgressConfig::default()
        };
        cfg.default_network_mode = NetworkMode::RestrictedEgress;
        cfg.runtime_default_egress = Some(
            normalize_egress_policy_against_ceiling(
                &EgressPolicy {
                    allow_public_internet: false,
                    allow_loopback_ports: vec![3000],
                    deny_cidrs: vec!["203.0.113.0/24".into()],
                },
                &cfg,
            )
            .unwrap(),
        );

        // Omitted network_mode inherits RestrictedEgress + runtime egress defaults.
        let inherited = resolve_mcp_session_policy(&SandboxPolicy::default(), &cfg).unwrap();
        assert_eq!(inherited.network_mode, Some(NetworkMode::RestrictedEgress));
        let inherited_ep = inherited.egress_policy.unwrap();
        assert!(!inherited_ep.allow_public_internet);
        assert_eq!(inherited_ep.allow_loopback_ports, vec![3000]);
        assert!(inherited_ep.deny_cidrs.contains(&"203.0.113.0/24".into()));

        // MCP requesting Host while runtime policy is RestrictedEgress is rejected.
        let host_attempt = SandboxPolicy {
            network_mode: Some(NetworkMode::Host),
            ..SandboxPolicy::default()
        };
        assert!(resolve_mcp_session_policy(&host_attempt, &cfg).is_err());

        // MCP requesting Disabled (stricter) is allowed.
        let disabled = resolve_mcp_session_policy(
            &SandboxPolicy {
                network_mode: Some(NetworkMode::Disabled),
                ..SandboxPolicy::default()
            },
            &cfg,
        )
        .unwrap();
        assert_eq!(disabled.network_mode, Some(NetworkMode::Disabled));

        // Partial egress_policy retains runtime deny_cidrs and cannot bypass runtime allow_public_internet=false.
        let partial_bypass = SandboxPolicy {
            network_mode: Some(NetworkMode::RestrictedEgress),
            egress_policy: Some(EgressPolicy {
                allow_public_internet: true,
                allow_loopback_ports: Vec::new(),
                deny_cidrs: Vec::new(),
            }),
            ..SandboxPolicy::default()
        };
        assert!(resolve_mcp_session_policy(&partial_bypass, &cfg).is_err());

        let partial_ok = resolve_mcp_session_policy(
            &SandboxPolicy {
                network_mode: Some(NetworkMode::RestrictedEgress),
                egress_policy: Some(EgressPolicy {
                    allow_public_internet: false,
                    allow_loopback_ports: vec![8080],
                    deny_cidrs: vec!["198.51.100.0/24".into()],
                }),
                ..SandboxPolicy::default()
            },
            &cfg,
        )
        .unwrap()
        .egress_policy
        .unwrap();
        assert!(partial_ok.deny_cidrs.contains(&"203.0.113.0/24".into()));
        assert!(partial_ok.deny_cidrs.contains(&"198.51.100.0/24".into()));
    }
}
