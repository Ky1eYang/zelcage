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
    /// Bearer token for Dashboard API, WebSocket and MCP (when `OAuth2` is off).
    #[arg(long, env = "ZELCAGE_TOKEN", hide_env_values = true)]
    token: String,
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
    /// Additional allowed workspace root directories (repeatable).
    #[arg(long = "allowed-root")]
    allowed_roots: Vec<PathBuf>,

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
    anyhow::ensure!(
        cli.token.len() >= 16,
        "ZELCAGE_TOKEN must be at least 16 bytes"
    );

    let token = BearerToken::new(cli.token.clone());
    let mcp_auth = build_mcp_auth(&cli, &token)?;

    let plugin_wasm = resolve_plugin_path(cli.plugin_wasm)?;
    let init_bin = resolve_init_path(cli.init_bin)?;
    let mut runner_cfg = RunnerConfig::discover(plugin_wasm, init_bin)?;
    for root in cli.allowed_roots {
        let canon = std::fs::canonicalize(&root).unwrap_or(root);
        runner_cfg.allowed_workspace_roots.push(canon);
    }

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

    let app = router(&sessions, token, mcp_auth, cli.web_dir);
    let listener = tokio::net::TcpListener::bind(cli.listen)
        .await
        .with_context(|| format!("bind {}", cli.listen))?;
    info!(addr = %listener.local_addr()?, "zelcage gateway listening");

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

fn build_mcp_auth(cli: &Cli, fallback: &BearerToken) -> anyhow::Result<McpAuth> {
    let Some(issuer) = cli.oauth2_issuer.clone() else {
        return Ok(McpAuth::Bearer(fallback.clone()));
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
