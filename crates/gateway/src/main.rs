use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use gateway::auth::{BearerToken, McpAuth, OAuth2Config, OAuth2Validator};
use gateway::db::SessionDb;
use gateway::registry::Registry;
use gateway::render_pool::RenderPool;
use gateway::routes::router;
use gateway::session::{GatewayEgressConfig, GatewayEnvironmentConfig, SessionManager};
use jsonwebtoken::{Algorithm, DecodingKey};
use protocol::{IpCidr, MAX_DENY_CIDRS, MAX_LOOPBACK_PORTS, NetworkMode, normalize_encoding_label};
use sandbox_runner::{RunnerConfig, SandboxRunner};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::info;

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum NetworkModeArg {
    #[value(name = "host")]
    Host,
    #[value(name = "restricted_egress")]
    RestrictedEgress,
    #[value(name = "disabled")]
    Disabled,
}

impl From<NetworkModeArg> for NetworkMode {
    fn from(arg: NetworkModeArg) -> Self {
        match arg {
            NetworkModeArg::Host => Self::Host,
            NetworkModeArg::RestrictedEgress => Self::RestrictedEgress,
            NetworkModeArg::Disabled => Self::Disabled,
        }
    }
}

#[derive(Debug, Parser)]
#[command(name = "zelcage", version, about)]
struct Cli {
    /// Listen address (keep on loopback unless fronted by TLS).
    #[arg(long, env = "ZELCAGE_LISTEN", default_value = "127.0.0.1:7681")]
    listen: SocketAddr,
    /// Bearer token for Dashboard API, WebSocket and MCP (auto-generated randomly if omitted).
    #[arg(
        long,
        env = "ZELCAGE_TOKEN",
        hide_env_values = true,
        conflicts_with = "no_token"
    )]
    token: Option<String>,
    /// Disable Bearer token authentication (for trusted loopback environments).
    #[arg(long = "no-token", env = "ZELCAGE_NO_TOKEN", conflicts_with = "token")]
    no_token: bool,
    /// Path to SQLite state database.
    #[arg(long, env = "ZELCAGE_DB")]
    db_path: Option<PathBuf>,
    /// Path to `zellij-bridge-plugin.wasm`.
    #[arg(long, env = "ZELCAGE_PLUGIN_WASM")]
    plugin_wasm: Option<PathBuf>,
    /// Path to `zelcage-sandbox-init`.
    #[arg(long, env = "ZELCAGE_INIT_BIN")]
    init_bin: Option<PathBuf>,
    /// Optional built frontend static directory (`web/dist`).
    #[arg(long, env = "ZELCAGE_WEB_DIR")]
    web_dir: Option<PathBuf>,
    /// Base directory for relative and auto-created session workspaces (default `$HOME/.zelcage`).
    #[arg(long = "workspace-root", env = "ZELCAGE_WORKSPACE_ROOT")]
    workspace_root: Option<PathBuf>,
    /// Additional allowed workspace root directories (repeatable).
    #[arg(long = "allowed-root")]
    allowed_roots: Vec<PathBuf>,
    /// Allowed browser CORS origins (repeatable or comma-separated; defaults to `*`, pass `none` to disable).
    #[arg(
        long = "cors-origin",
        env = "ZELCAGE_CORS_ORIGIN",
        value_delimiter = ',',
        default_value = "*"
    )]
    cors_origins: Vec<String>,
    /// Persistent directory for asciicast v2 `.cast` recordings (default `<workspace-root>/recordings`).
    #[arg(long = "recordings-dir", env = "ZELCAGE_RECORDINGS_DIR")]
    recordings_dir: Option<PathBuf>,
    /// Hard per-recording byte limit (default 100 MiB).
    #[arg(long = "max-recording-bytes", env = "ZELCAGE_MAX_RECORDING_BYTES")]
    max_recording_bytes: Option<u64>,
    /// Optional path to `agg` binary for GIF export (auto-detected via PATH if omitted).
    #[arg(long = "agg-bin", env = "ZELCAGE_AGG_BIN")]
    agg_bin: Option<PathBuf>,
    /// Comma-separated Nerd Font / monospace font families passed to `agg --font-family`.
    #[arg(long = "agg-font-family", env = "ZELCAGE_AGG_FONT_FAMILY")]
    agg_font_family: Option<String>,
    /// Optional custom font directory passed to `agg --font-dir`.
    #[arg(long = "agg-font-dir", env = "ZELCAGE_AGG_FONT_DIR")]
    agg_font_dir: Option<PathBuf>,

    // --- Default Network / Egress Policy ---
    /// Default sandbox network isolation mode (`host`, `restricted_egress`, or `disabled`).
    #[arg(
        long = "default-network-mode",
        env = "ZELCAGE_DEFAULT_NETWORK_MODE",
        value_enum,
        default_value_t = NetworkModeArg::Host
    )]
    default_network_mode: NetworkModeArg,
    /// Allow public internet egress in `restricted_egress` sessions (can be further disabled per session).
    #[arg(
        long = "egress-allow-public-internet",
        env = "ZELCAGE_EGRESS_ALLOW_PUBLIC_INTERNET",
        default_value_t = true,
        action = clap::ArgAction::Set
    )]
    egress_allow_public_internet: bool,
    /// Comma-separated / repeatable host loopback ports allowed in `restricted_egress` sessions (also acts as ceiling).
    #[arg(
        long = "egress-allow-loopback-port",
        env = "ZELCAGE_EGRESS_ALLOW_LOOPBACK_PORT",
        value_delimiter = ','
    )]
    egress_allow_loopback_ports: Vec<u16>,
    /// Comma-separated / repeatable extra CIDR ranges denied in all `restricted_egress` sessions.
    #[arg(
        long = "egress-deny-cidr",
        env = "ZELCAGE_EGRESS_DENY_CIDR",
        value_delimiter = ','
    )]
    egress_deny_cidrs: Vec<String>,
    /// Default terminal character encoding for new sessions (default `utf-8`).
    #[arg(
        long = "default-encoding",
        env = "ZELCAGE_DEFAULT_ENCODING",
        default_value = "utf-8"
    )]
    default_encoding: String,
    /// Extra host tool directories mounted read-only and prepended to sandbox `PATH` (repeatable or comma-separated).
    #[arg(
        long = "default-path",
        env = "ZELCAGE_DEFAULT_PATH",
        value_delimiter = ','
    )]
    default_paths: Vec<String>,
    /// Shared read-write output directory mounted at `/shared` inside sessions (default `<workspace-root>/shared`; setting this flag enables it by default).
    #[arg(long = "shared-dir", env = "ZELCAGE_SHARED_DIR")]
    shared_dir: Option<String>,
    /// Enable mounting the shared read-write output directory at `/shared` by default for new sessions.
    #[arg(long = "shared-dir-enabled", env = "ZELCAGE_SHARED_DIR_ENABLED")]
    shared_dir_enabled: bool,

    // --- Optional OAuth2 for /mcp ---
    #[arg(long, env = "ZELCAGE_OAUTH2_ISSUER")]
    oauth2_issuer: Option<String>,
    #[arg(long, env = "ZELCAGE_OAUTH2_AUDIENCE")]
    oauth2_audience: Option<String>,
    #[arg(long, env = "ZELCAGE_OAUTH2_RESOURCE_URL")]
    oauth2_resource_url: Option<String>,
    #[arg(long, env = "ZELCAGE_OAUTH2_JWT_SECRET", hide_env_values = true)]
    oauth2_jwt_secret: Option<String>,
    #[arg(long, env = "ZELCAGE_OAUTH2_JWT_PUBLIC_KEY")]
    oauth2_jwt_public_key: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let cli = Cli::parse();
    let (token, generated_token) = if cli.no_token {
        (None, None)
    } else if let Some(raw) = cli.token.as_deref() {
        anyhow::ensure!(
            raw.len() >= 16,
            "ZELCAGE_TOKEN / --token must be at least 16 bytes"
        );
        (Some(BearerToken::new(raw)), None)
    } else {
        let random = gateway::auth::generate_random_token()
            .context("generate random startup bearer token")?;
        (Some(BearerToken::new(random.clone())), Some(random))
    };
    let mcp_auth = build_mcp_auth(&cli, token.as_ref())?;

    let runner_cfg = build_runner_config(&cli)?;
    let workspace_root_display = runner_cfg.workspace_root.clone();
    let recordings_dir_display = runner_cfg.recordings_dir.clone();
    let agg_available = runner_cfg.agg_bin.is_some();

    let db_path = cli
        .db_path
        .clone()
        .unwrap_or_else(|| runner_cfg.state_root.join("gateway.db"));
    let db = SessionDb::open(&db_path)
        .await
        .with_context(|| format!("open sqlite {}", db_path.display()))?;

    let default_encoding = normalize_encoding_label(&cli.default_encoding)
        .map_err(|e| anyhow::anyhow!("--default-encoding: {e}"))?
        .to_owned();
    let env_config = build_environment_config(&cli, &runner_cfg).await?;
    let egress_config_base = build_egress_config(&cli)?;
    let listener = tokio::net::TcpListener::bind(cli.listen)
        .await
        .with_context(|| format!("bind {}", cli.listen))?;
    let local_addr = listener.local_addr()?;
    let egress_config = GatewayEgressConfig {
        gateway_listen_port: Some(local_addr.port()),
        ..egress_config_base
    };
    let default_net_mode = egress_config.default_network_mode;

    let tracker = TaskTracker::new();
    let shutdown = CancellationToken::new();
    let sessions = Arc::new(
        SessionManager::new(
            SandboxRunner::new(runner_cfg),
            db,
            Arc::new(Registry::default()),
            RenderPool::default_pool(),
            tracker.clone(),
            shutdown.clone(),
        )
        .with_egress_config(egress_config)
        .with_environment_config(env_config)
        .with_default_encoding(default_encoding.clone()),
    );
    sessions.reconcile_on_startup().await;

    let app = router(&sessions, token, mcp_auth, cli.web_dir, &cli.cors_origins);
    print_startup_banner(
        local_addr,
        &workspace_root_display,
        &recordings_dir_display,
        agg_available,
        default_net_mode,
        &default_encoding,
        &cli.cors_origins,
        generated_token.as_deref(),
        cli.no_token,
        cli.oauth2_issuer.is_some(),
    );
    info!(addr = %local_addr, "zelcage gateway listening");

    let signal_token = shutdown.clone();
    tracker.spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        signal_token.cancel();
    });

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown.clone().cancelled_owned())
        .await?;
    shutdown.cancel();
    tracker.close();
    tracker.wait().await;
    Ok(())
}

fn build_runner_config(cli: &Cli) -> anyhow::Result<RunnerConfig> {
    let plugin_wasm = resolve_plugin_path(cli.plugin_wasm.clone())?;
    let init_bin = resolve_init_path(cli.init_bin.clone())?;
    let mut runner_cfg = RunnerConfig::discover(plugin_wasm, init_bin)?;
    if let Some(ws_root) = cli.workspace_root.clone() {
        let expanded = expand_cli_tilde(ws_root)?;
        std::fs::create_dir_all(&expanded)
            .with_context(|| format!("create workspace root {}", expanded.display()))?;
        let canon = std::fs::canonicalize(&expanded).unwrap_or(expanded);
        runner_cfg.workspace_root.clone_from(&canon);
        runner_cfg.allowed_workspace_roots = vec![canon];
    } else {
        std::fs::create_dir_all(&runner_cfg.workspace_root).with_context(|| {
            format!(
                "create default workspace root {}",
                runner_cfg.workspace_root.display()
            )
        })?;
        runner_cfg.workspace_root = std::fs::canonicalize(&runner_cfg.workspace_root)
            .unwrap_or_else(|_| runner_cfg.workspace_root.clone());
        runner_cfg.allowed_workspace_roots = vec![runner_cfg.workspace_root.clone()];
    }
    for root in &cli.allowed_roots {
        let expanded = expand_cli_tilde(root.clone())?;
        let canon = std::fs::canonicalize(&expanded).unwrap_or(expanded);
        if !runner_cfg.allowed_workspace_roots.contains(&canon) {
            runner_cfg.allowed_workspace_roots.push(canon);
        }
    }
    apply_recording_cli_opts(cli, &mut runner_cfg)?;
    Ok(runner_cfg)
}

async fn build_environment_config(
    cli: &Cli,
    runner_cfg: &RunnerConfig,
) -> anyhow::Result<GatewayEnvironmentConfig> {
    let raw_paths: Vec<String> = cli
        .default_paths
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let (canonical_paths, _) = sandbox_runner::spec::resolve_extra_paths(runner_cfg, &raw_paths)
        .await
        .map_err(|e| anyhow::anyhow!("--default-path: {e}"))?;
    let shared_dir_enabled = cli.shared_dir_enabled || cli.shared_dir.is_some();
    let shared_dir = if shared_dir_enabled {
        sandbox_runner::spec::resolve_shared_dir(runner_cfg, cli.shared_dir.as_deref())
            .await
            .map_err(|e| anyhow::anyhow!("--shared-dir: {e}"))?
    } else {
        runner_cfg.workspace_root.join("shared")
    };
    Ok(GatewayEnvironmentConfig {
        extra_paths: canonical_paths
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        shared_dir_enabled,
        shared_dir,
    })
}

fn build_egress_config(cli: &Cli) -> anyhow::Result<GatewayEgressConfig> {
    anyhow::ensure!(
        cli.egress_allow_loopback_ports.len() <= MAX_LOOPBACK_PORTS,
        "at most {MAX_LOOPBACK_PORTS} loopback ports allowed"
    );
    anyhow::ensure!(
        !cli.egress_allow_loopback_ports.contains(&0),
        "--egress-allow-loopback-port cannot contain port 0"
    );
    anyhow::ensure!(
        cli.egress_deny_cidrs.len() <= MAX_DENY_CIDRS,
        "at most {MAX_DENY_CIDRS} deny CIDRs allowed"
    );
    let mut extra_deny_cidrs = Vec::with_capacity(cli.egress_deny_cidrs.len());
    for raw in &cli.egress_deny_cidrs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        IpCidr::parse(trimmed).map_err(|e| anyhow::anyhow!("--egress-deny-cidr: {e}"))?;
        extra_deny_cidrs.push(trimmed.to_owned());
    }
    let allowed_loopback_ports = (!cli.egress_allow_loopback_ports.is_empty())
        .then(|| cli.egress_allow_loopback_ports.clone());
    Ok(GatewayEgressConfig {
        default_network_mode: cli.default_network_mode.into(),
        allow_public_internet: cli.egress_allow_public_internet,
        allowed_loopback_ports,
        extra_deny_cidrs,
        gateway_listen_port: None,
        runtime_default_egress: None,
    })
}

fn apply_recording_cli_opts(cli: &Cli, runner_cfg: &mut RunnerConfig) -> anyhow::Result<()> {
    let recordings_dir = if let Some(dir) = &cli.recordings_dir {
        expand_cli_tilde(dir.clone())?
    } else {
        runner_cfg.workspace_root.join("recordings")
    };
    std::fs::create_dir_all(&recordings_dir)
        .with_context(|| format!("create recordings dir {}", recordings_dir.display()))?;
    runner_cfg.recordings_dir = std::fs::canonicalize(&recordings_dir).unwrap_or(recordings_dir);
    if let Some(cap) = cli.max_recording_bytes {
        anyhow::ensure!(
            cap >= 64 * 1024,
            "ZELCAGE_MAX_RECORDING_BYTES / --max-recording-bytes must be at least 65536"
        );
        runner_cfg.max_recording_bytes = cap;
    }
    if let Some(agg) = &cli.agg_bin {
        let expanded = expand_cli_tilde(agg.clone())?;
        runner_cfg.agg_bin = Some(std::fs::canonicalize(&expanded).unwrap_or(expanded));
    }
    if let Some(ff) = &cli.agg_font_family {
        runner_cfg.agg_font_family = (!ff.trim().is_empty()).then(|| ff.clone());
    }
    if let Some(fdir) = &cli.agg_font_dir {
        let expanded = expand_cli_tilde(fdir.clone())?;
        runner_cfg.agg_font_dir = Some(std::fs::canonicalize(&expanded).unwrap_or(expanded));
    }
    Ok(())
}

fn build_mcp_auth(cli: &Cli, fallback: Option<&BearerToken>) -> anyhow::Result<McpAuth> {
    let Some(issuer) = cli.oauth2_issuer.clone() else {
        return Ok(match fallback {
            Some(tok) => McpAuth::Bearer(tok.clone()),
            None => McpAuth::None,
        });
    };
    let audience = cli
        .oauth2_audience
        .clone()
        .context("--oauth2-audience is required when --oauth2-issuer is set")?;
    let resource_url = cli
        .oauth2_resource_url
        .clone()
        .unwrap_or_else(|| format!("http://{}/mcp", cli.listen));

    let (decoding_key, algorithm) = if let Some(pem_path) = &cli.oauth2_jwt_public_key {
        let pem = std::fs::read(pem_path)
            .with_context(|| format!("read public key {}", pem_path.display()))?;
        (DecodingKey::from_rsa_pem(&pem)?, Algorithm::RS256)
    } else if let Some(secret) = &cli.oauth2_jwt_secret {
        (
            DecodingKey::from_secret(secret.as_bytes())?,
            Algorithm::HS256,
        )
    } else {
        anyhow::bail!("--oauth2-jwt-secret or --oauth2-jwt-public-key is required for OAuth2");
    };

    Ok(McpAuth::OAuth2(Arc::new(OAuth2Validator::new(
        OAuth2Config {
            resource_url,
            issuer,
            audience,
            decoding_key,
            algorithm,
            leeway_secs: 30,
            scopes_supported: vec!["mcp:tools".into()],
        },
    ))))
}

fn resolve_plugin_path(explicit: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    if let Some(p) = explicit {
        return p
            .canonicalize()
            .with_context(|| format!("plugin wasm {}", p.display()));
    }
    if let Some(state_root) = default_state_root()
        && let Some(extracted) = gateway::embedded::extract_plugin_wasm(&state_root)?
    {
        return Ok(extracted);
    }
    let candidates = [
        PathBuf::from("target/wasm32-wasip1/release-wasm/zellij-bridge-plugin.wasm"),
        PathBuf::from("target/wasm32-wasip1/release/zellij-bridge-plugin.wasm"),
    ];
    for c in candidates {
        if c.exists() {
            return Ok(c.canonicalize()?);
        }
    }
    anyhow::bail!(
        "zellij-bridge-plugin.wasm not found; pass --plugin-wasm or build with the `bundle` feature"
    )
}

fn resolve_init_path(explicit: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    if let Some(p) = explicit {
        return p
            .canonicalize()
            .with_context(|| format!("init binary {}", p.display()));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("zelcage-sandbox-init");
        if sibling.exists() {
            return Ok(sibling.canonicalize()?);
        }
    }
    for c in [
        PathBuf::from("target/release/zelcage-sandbox-init"),
        PathBuf::from("target/debug/zelcage-sandbox-init"),
    ] {
        if c.exists() {
            return Ok(c.canonicalize()?);
        }
    }
    if let Some(found) = sandbox_runner::config::which("zelcage-sandbox-init") {
        return Ok(found.canonicalize()?);
    }
    anyhow::bail!("zelcage-sandbox-init not found alongside `zelcage` or in PATH; pass --init-bin")
}

fn default_state_root() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(|d| PathBuf::from(d).join("zellij-gw"))
}

fn expand_cli_tilde(path: PathBuf) -> anyhow::Result<PathBuf> {
    let Some(s) = path.to_str() else {
        return Ok(path);
    };
    if s == "~" {
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        return Ok(PathBuf::from(home));
    }
    if let Some(rest) = s.strip_prefix("~/") {
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        return Ok(PathBuf::from(home).join(rest));
    }
    Ok(path)
}

#[allow(clippy::too_many_arguments)]
fn print_startup_banner(
    addr: SocketAddr,
    workspace_root: &std::path::Path,
    recordings_dir: &std::path::Path,
    agg_available: bool,
    default_net_mode: NetworkMode,
    default_encoding: &str,
    cors_origins: &[String],
    generated_token: Option<&str>,
    no_token: bool,
    oauth2_enabled: bool,
) {
    let cors_display = if cors_origins.is_empty()
        || cors_origins
            .iter()
            .all(|o| o.trim().eq_ignore_ascii_case("none"))
    {
        "disabled".to_owned()
    } else {
        cors_origins.join(", ")
    };

    let dash_url = format!("http://{addr}");
    let mcp_url = format!("http://{addr}/mcp");
    println!();
    println!("╔══════════════════════════════════════════════════════════════╗");
    println!("║  zelcage v{:<51}║", env!("CARGO_PKG_VERSION"));
    println!("╠══════════════════════════════════════════════════════════════╣");
    println!("║  Dashboard : {:<48}║", truncate_banner(&dash_url, 48));
    println!("║  MCP URL   : {:<48}║", truncate_banner(&mcp_url, 48));
    println!(
        "║  Workspace : {:<48}║",
        truncate_banner(workspace_root.to_string_lossy().as_ref(), 48)
    );
    println!(
        "║  Recordings: {:<48}║",
        truncate_banner(recordings_dir.to_string_lossy().as_ref(), 48)
    );
    let gif_status = if agg_available {
        "agg detected (enabled)"
    } else {
        "agg not found (Web .cast replay still active)"
    };
    println!("║  GIF Export: {gif_status:<48}║");
    let net_label = match default_net_mode {
        NetworkMode::Host => "host (unrestricted)",
        NetworkMode::RestrictedEgress => "restricted_egress (proxy + CIDR guard)",
        NetworkMode::Disabled => "disabled (--unshare-net offline)",
    };
    println!("║  Network   : {net_label:<48}║");
    println!("║  Encoding  : {default_encoding:<48}║");
    println!("║  CORS      : {:<48}║", truncate_banner(&cors_display, 48));
    if let Some(tok) = generated_token {
        println!("║  Auth      : Random Bearer Token (auto-generated)            ║");
        println!("║  Token     : {tok:<48}║");
        println!("║  Tip       : pass `--token <SECRET>` or `--no-token`         ║");
    } else if no_token {
        let mcp_mode = if oauth2_enabled {
            "DISABLED for Dashboard/WS (OAuth2 on /mcp)"
        } else {
            "DISABLED (--no-token)"
        };
        println!("║  Auth      : {mcp_mode:<48}║");
    } else if oauth2_enabled {
        println!("║  Auth      : Bearer (configured) + OAuth2 on /mcp            ║");
    } else {
        println!("║  Auth      : Bearer (configured)                             ║");
    }
    println!("╚══════════════════════════════════════════════════════════════╝");
    println!();
}

fn truncate_banner(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_owned();
    }
    let keep = max_chars.saturating_sub(3);
    let tail: String = s
        .chars()
        .rev()
        .take(keep)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("...{tail}")
}
