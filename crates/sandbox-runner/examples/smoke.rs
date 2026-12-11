//! Phase 1 end-to-end smoke test (requires bwrap, systemd --user, zellij).
//!
//! ```bash
//! cargo build -p zellij-bridge-plugin --target wasm32-wasip1 --profile release-wasm
//! cargo build -p sandbox-runner --bin zelcage-sandbox-init
//! cargo run -p sandbox-runner --example smoke -- <workspace-dir>
//! ```

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};
use protocol::bridge::{BridgeData, BridgeResponse, ScrollbackRequest, WriteRequest};
use protocol::{SandboxPolicy, SessionId};
use sandbox_runner::spec::{SandboxSpec, resolve_workspace};
use sandbox_runner::{RunnerConfig, SandboxRunner, TermSize};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sandbox_runner=debug".into()),
        )
        .init();

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let plugin = root.join("target/wasm32-wasip1/release-wasm/zellij-bridge-plugin.wasm");
    let init = root.join("target/debug/zelcage-sandbox-init");
    let workspace = std::env::args().nth(1).unwrap_or_else(|| "smoke".into());

    let cfg = RunnerConfig::discover(plugin.canonicalize()?, init.canonicalize()?)?;
    let runner = SandboxRunner::new(cfg);
    let id = SessionId::parse(&uuid::Uuid::now_v7().simple().to_string())?;
    let spec = SandboxSpec {
        session_id: id.clone(),
        workspace: resolve_workspace(runner.config(), &workspace).await?,
        policy: SandboxPolicy::default(),
        size: TermSize {
            cols: 120,
            rows: 40,
        },
        encoding: protocol::DEFAULT_ENCODING.to_owned(),
        extra_path_entries: Vec::new(),
        extra_ro_mounts: Vec::new(),
        shared_dir: None,
    };
    let mut handle = runner.spawn(spec).await?;
    if let Ok(secs) = std::env::var("SMOKE_HOLD") {
        println!("HOLD id={id} paths={:?}", runner.paths(&id));
        tokio::time::sleep(Duration::from_secs(secs.parse().unwrap_or(60))).await;
    }
    let result = exercise(&handle).await;
    println!("stats before destroy: {:?}", handle.stats().await);
    handle.destroy().await?;
    let leftover = runner.paths(&id).socket_dir.exists();
    println!("socket dir removed: {}", !leftover);
    result
}

async fn exercise(handle: &sandbox_runner::SandboxHandle) -> anyhow::Result<()> {
    let ctl = handle.ctl();
    // `spawn` already waited for the plugin; this must succeed immediately.
    println!("ping: {:?}", ctl.ping().await?);

    let topo = ctl.topology().await?;
    println!("topology: {}", serde_json::to_string_pretty(&topo)?);
    let BridgeResponse::Ok {
        data: BridgeData::Topology(t),
    } = topo
    else {
        bail!("unexpected topology reply");
    };
    let pane = t
        .tabs
        .iter()
        .flat_map(|t| &t.panes)
        .next()
        .context("no terminal pane")?
        .pane_id;

    let w = ctl
        .write(&WriteRequest {
            pane_id: pane,
            text: Some("echo zelcage-$((40+2)); ls ~/.ssh 2>&1 | head -1\n".into()),
            bytes: None,
        })
        .await?;
    println!("write: {w:?}");
    tokio::time::sleep(Duration::from_millis(800)).await;

    let sb = ctl
        .scrollback(&ScrollbackRequest {
            pane_id: pane,
            full: false,
            max_lines: None,
        })
        .await?;
    println!("scrollback: {}", serde_json::to_string_pretty(&sb)?);
    let dump = ctl.dump_screen(pane, false, false).await?;
    println!("dump-screen:\n{}", dump.trim_end());
    if !dump.contains("zelcage-42") {
        bail!("command output not observed");
    }
    Ok(())
}
