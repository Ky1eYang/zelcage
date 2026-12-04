use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use gateway::auth::BearerToken;
use gateway::registry::Registry;
use gateway::routes::{AppState, router};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::info;

#[derive(Debug, Parser)]
#[command(name = "zelcage-gateway", version, about)]
struct Cli {
    /// Listen address (keep on loopback unless fronted by TLS).
    #[arg(long, env = "ZELCAGE_LISTEN", default_value = "127.0.0.1:7681")]
    listen: SocketAddr,
    /// Bearer token for Dashboard API, WebSocket and MCP.
    #[arg(long, env = "ZELCAGE_TOKEN", hide_env_values = true)]
    token: String,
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

    let tracker = TaskTracker::new();
    let shutdown = CancellationToken::new();
    let state = AppState {
        registry: Arc::new(Registry::default()),
    };
    let app = router(state, BearerToken::new(cli.token));

    let listener = tokio::net::TcpListener::bind(cli.listen)
        .await
        .with_context(|| format!("bind {}", cli.listen))?;
    info!(addr = %cli.listen, "zelcage gateway listening");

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
