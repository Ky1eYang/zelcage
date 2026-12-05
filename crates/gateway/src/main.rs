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
use gateway::session::SessionManager;
use jsonwebtoken::{Algorithm, DecodingKey};
use sandbox_runner::{RunnerConfig, SandboxRunner};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::info;

#[derive(Debug, Parser)]
#[command(name = "zelcage-gateway", version, about)]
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

    let plugin_wasm = resolve_plugin_path(cli.plugin_wasm)?;
    let init_bin = resolve_init_path(cli.init_bin)?;
    let mut runner_cfg = RunnerConfig::discover(plugin_wasm, init_bin)?;
    if let Some(ws_root) = cli.workspace_root {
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
    for root in cli.allowed_roots {
        let expanded = expand_cli_tilde(root)?;
        let canon = std::fs::canonicalize(&expanded).unwrap_or(expanded);
        if !runner_cfg.allowed_workspace_roots.contains(&canon) {
            runner_cfg.allowed_workspace_roots.push(canon);
        }
    }
    let workspace_root_display = runner_cfg.workspace_root.clone();

    let db_path = cli
        .db_path
        .unwrap_or_else(|| runner_cfg.state_root.join("gateway.db"));
    let db = SessionDb::open(&db_path)
        .await
        .with_context(|| format!("open sqlite {}", db_path.display()))?;

    let tracker = TaskTracker::new();
    let shutdown = CancellationToken::new();
    let sessions = Arc::new(SessionManager::new(
        SandboxRunner::new(runner_cfg),
        db,
        Arc::new(Registry::default()),
        RenderPool::default_pool(),
        tracker.clone(),
        shutdown.clone(),
    ));
    sessions.reconcile_on_startup().await;

    let app = router(&sessions, token, mcp_auth, cli.web_dir, &cli.cors_origins);
    let listener = tokio::net::TcpListener::bind(cli.listen)
        .await
        .with_context(|| format!("bind {}", cli.listen))?;
    let local_addr = listener.local_addr()?;
    print_startup_banner(
        local_addr,
        &workspace_root_display,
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
    let candidates = [
        PathBuf::from("target/wasm32-wasip1/release-wasm/zellij-bridge-plugin.wasm"),
        PathBuf::from("target/wasm32-wasip1/release/zellij-bridge-plugin.wasm"),
    ];
    for c in candidates {
        if c.exists() {
            return Ok(c.canonicalize()?);
        }
    }
    anyhow::bail!("zellij-bridge-plugin.wasm not found; pass --plugin-wasm")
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
    anyhow::bail!("zelcage-sandbox-init not found; pass --init-bin")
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

fn print_startup_banner(
    addr: SocketAddr,
    workspace_root: &std::path::Path,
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
