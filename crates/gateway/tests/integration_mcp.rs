#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    clippy::similar_names
)]

use std::io::Cursor;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::{SinkExt, StreamExt};
use gateway::auth::{BearerToken, McpAuth, OAuth2Config, OAuth2Validator};
use gateway::db::SessionDb;
use gateway::registry::Registry;
use gateway::render_pool::RenderPool;
use gateway::routes::router;
use gateway::session::SessionManager;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, encode};
use protocol::Topology;
use reqwest::StatusCode;
use sandbox_runner::{RunnerConfig, SandboxRunner};
use serde::Serialize;
use tokio_tungstenite::tungstenite::{Message as WsMsg, client::IntoClientRequest};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

struct TestGateway {
    addr: SocketAddr,
    token: String,
    state_root: PathBuf,
    shutdown: CancellationToken,
    tracker: TaskTracker,
    sessions: Arc<SessionManager>,
}

impl TestGateway {
    async fn start(dir: &std::path::Path, mcp_auth_override: Option<McpAuth>) -> Self {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| "warn,sandbox_runner=debug,gateway=debug".into()),
            )
            .try_init();
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let plugin = repo
            .join("target/wasm32-wasip1/release-wasm/zellij-bridge-plugin.wasm")
            .canonicalize()
            .expect("build wasm plugin first");
        let init = repo
            .join("target/debug/zelcage-sandbox-init")
            .canonicalize()
            .expect("build zelcage-sandbox-init first");

        let state_root = dir.join("s");
        let mut cfg = RunnerConfig::discover(plugin, init).unwrap();
        cfg.state_root = state_root.clone();
        cfg.allowed_workspace_roots
            .push(dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf()));

        let db = SessionDb::open(&dir.join("gw.db")).await.unwrap();
        let tracker = TaskTracker::new();
        let shutdown = CancellationToken::new();
        let sessions = Arc::new(SessionManager::new(
            SandboxRunner::new(cfg),
            db,
            Arc::new(Registry::default()),
            RenderPool::new(2),
            tracker.clone(),
            shutdown.clone(),
        ));

        let token = "integration-bearer-secret".to_owned();
        let bearer = BearerToken::new(token.clone());
        let mcp_auth = mcp_auth_override.unwrap_or_else(|| McpAuth::Bearer(bearer.clone()));
        let app = router(&sessions, Some(bearer), mcp_auth, None, &[]);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = shutdown.clone();
        tracker.spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(stop.cancelled_owned())
                .await;
        });

        Self {
            addr,
            token,
            state_root,
            shutdown,
            tracker,
            sessions,
        }
    }

    async fn stop(self) {
        self.shutdown.cancel();
        self.tracker.close();
        self.tracker.wait().await;
    }
}

async fn mcp_call(
    client: &reqwest::Client,
    base: &str,
    bearer: &str,
    id: u64,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let resp = client
        .post(format!("{base}/mcp"))
        .bearer_auth(bearer)
        .header("Accept", "application/json, text/event-stream")
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "mcp {method} failed");
    resp.json().await.unwrap()
}

async fn mcp_tool(
    client: &reqwest::Client,
    base: &str,
    bearer: &str,
    id: u64,
    name: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let res = mcp_call(
        client,
        base,
        bearer,
        id,
        "tools/call",
        serde_json::json!({ "name": name, "arguments": arguments }),
    )
    .await;
    assert!(res.get("error").is_none(), "tool {name} rpc error: {res}");
    res
}

#[tokio::test]
#[ignore = "requires Linux bwrap, systemd-run --user, Landlock, and zellij"]
async fn mcp_all_9_tools_focus_free_wait_render_and_ws_handoff() {
    let tag = &uuid::Uuid::now_v7().simple().to_string()[..8];
    let dir = std::env::temp_dir().join(format!("zcm-{tag}"));
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let gw = TestGateway::start(&dir, None).await;
    let base = format!("http://{}", gw.addr);
    let client = reqwest::Client::new();

    // 1. Initialize & list_tools (verify 9 tools and NO attach tool)
    let _ = mcp_call(
        &client,
        &base,
        &gw.token,
        1,
        "initialize",
        serde_json::json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "e2e", "version": "0.1.0" }
        }),
    )
    .await;

    let listed = mcp_call(
        &client,
        &base,
        &gw.token,
        2,
        "tools/list",
        serde_json::json!({}),
    )
    .await;
    let tool_names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(tool_names.len(), 9);
    assert!(!tool_names.contains(&"attach"));

    // 2. create_session
    let created = mcp_tool(
        &client,
        &base,
        &gw.token,
        3,
        "create_session",
        serde_json::json!({
            "name": "e2e-session",
            "workspace": ws.to_str().unwrap(),
            "initial_cols": 120,
            "initial_rows": 40
        }),
    )
    .await;
    let sc = &created["result"]["structuredContent"];
    let session_id = sc["session_id"].as_str().unwrap().to_owned();
    let pane1 = sc["pane_id"].as_u64().unwrap();
    let tab1 = sc["tab_id"].as_u64().unwrap();

    // 3. action: create P2 with --no-focus so P1 remains focused
    let new_pane_res = mcp_tool(
        &client,
        &base,
        &gw.token,
        4,
        "action",
        serde_json::json!({
            "session_id": session_id,
            "tab_id": tab1,
            "op": "new_pane",
            "direction": "right",
            "name": "agent-pane"
        }),
    )
    .await;
    let pane2 = new_pane_res["result"]["structuredContent"]["pane_id"]
        .as_u64()
        .unwrap();
    assert_ne!(pane1, pane2);

    // 4. get_topology verifies P1 is still focused
    let topo_res = mcp_tool(
        &client,
        &base,
        &gw.token,
        5,
        "get_topology",
        serde_json::json!({ "session_id": session_id }),
    )
    .await;
    let topo: Topology =
        serde_json::from_value(topo_res["result"]["structuredContent"].clone()).unwrap();
    let p1_info = topo.tabs[0]
        .panes
        .iter()
        .find(|p| u64::from(p.pane_id.0) == pane1)
        .unwrap();
    let p2_info_before = topo.tabs[0]
        .panes
        .iter()
        .find(|p| u64::from(p.pane_id.0) == pane2)
        .unwrap()
        .clone();
    assert!(p1_info.is_focused, "pane1 lost focus after new_pane");

    // 5. run_command on P2 (capture_exit_code: false) while P1 remains focused
    let run1 = mcp_tool(
        &client,
        &base,
        &gw.token,
        6,
        "run_command",
        serde_json::json!({
            "session_id": session_id,
            "pane_id": pane2,
            "command": "printf '\\033[32mGREEN_TABLE\\033[0m\\n'",
            "wait": { "mode": "regex", "regex": "GREEN_TABLE", "timeout_ms": 5000 }
        }),
    )
    .await;
    let run1_sc = &run1["result"]["structuredContent"];
    assert_eq!(run1_sc["wait_status"], "matched");
    assert!(run1_sc["text"].as_str().unwrap().contains("GREEN_TABLE"));
    assert!(run1_sc.get("exit_code").is_none());

    // Confirm P1 is STILL focused!
    let topo_after = mcp_tool(
        &client,
        &base,
        &gw.token,
        7,
        "get_topology",
        serde_json::json!({ "session_id": session_id }),
    )
    .await;
    let topo2: Topology =
        serde_json::from_value(topo_after["result"]["structuredContent"].clone()).unwrap();
    assert!(
        topo2.tabs[0]
            .panes
            .iter()
            .find(|p| u64::from(p.pane_id.0) == pane1)
            .unwrap()
            .is_focused,
        "pane1 lost focus after write to pane2"
    );

    // 6. run_command with capture_exit_code: true
    let run_ec = mcp_tool(
        &client,
        &base,
        &gw.token,
        8,
        "run_command",
        serde_json::json!({
            "session_id": session_id,
            "pane_id": pane2,
            "command": "(exit 42)",
            "capture_exit_code": true,
            "wait": { "mode": "idle", "idle_ms": 300, "timeout_ms": 5000 }
        }),
    )
    .await;
    assert_eq!(run_ec["result"]["structuredContent"]["exit_code"], 42);

    // 7. send_input (text without newline + Ctrl+c) interrupts sleep 30
    let _ = mcp_tool(
        &client,
        &base,
        &gw.token,
        9,
        "run_command",
        serde_json::json!({
            "session_id": session_id,
            "pane_id": pane2,
            "command": "sleep 30",
            "wait": { "mode": "fixed_ms", "fixed_ms": 200, "timeout_ms": 2000 }
        }),
    )
    .await;
    let interrupted = mcp_tool(
        &client,
        &base,
        &gw.token,
        10,
        "send_input",
        serde_json::json!({
            "session_id": session_id,
            "pane_id": pane2,
            "keys": ["Ctrl+c"],
            "wait": { "mode": "idle", "idle_ms": 300, "timeout_ms": 4000 }
        }),
    )
    .await;
    assert_eq!(
        interrupted["result"]["structuredContent"]["wait_status"],
        "idle"
    );

    // 8. wait_for hard timeout on sleep 60
    let _ = mcp_tool(
        &client,
        &base,
        &gw.token,
        11,
        "run_command",
        serde_json::json!({
            "session_id": session_id,
            "pane_id": pane2,
            "command": "sleep 60",
            "wait": { "mode": "none", "timeout_ms": 1000 }
        }),
    )
    .await;
    let timed_out = mcp_tool(
        &client,
        &base,
        &gw.token,
        12,
        "wait_for",
        serde_json::json!({
            "session_id": session_id,
            "pane_id": pane2,
            "wait": { "mode": "regex", "regex": "NEVER_APPEARS", "timeout_ms": 1200 }
        }),
    )
    .await;
    let to_sc = &timed_out["result"]["structuredContent"];
    assert_eq!(to_sc["wait_status"], "timeout");
    let elapsed = to_sc["elapsed_ms"].as_u64().unwrap();
    assert!((1000..=3000).contains(&elapsed), "elapsed={elapsed}");

    // Interrupt sleep 60 on P2
    let _ = mcp_tool(
        &client,
        &base,
        &gw.token,
        13,
        "send_input",
        serde_json::json!({
            "session_id": session_id,
            "pane_id": pane2,
            "keys": ["Ctrl+c"],
            "wait": { "mode": "idle", "idle_ms": 250, "timeout_ms": 3000 }
        }),
    )
    .await;

    // 9. snapshot & screenshot (PNG + WebP) — verify read-only & geometry unchanged
    let snap = mcp_tool(
        &client,
        &base,
        &gw.token,
        14,
        "snapshot",
        serde_json::json!({ "session_id": session_id, "pane_id": pane2, "lines": 50 }),
    )
    .await;
    assert!(
        snap["result"]["structuredContent"]["text"]
            .as_str()
            .unwrap()
            .contains("GREEN_TABLE")
    );

    let shot_png = mcp_tool(
        &client,
        &base,
        &gw.token,
        15,
        "screenshot",
        serde_json::json!({
            "session_id": session_id,
            "pane_id": pane2,
            "theme": "dark",
            "format": "png",
            "include_text_preview": true
        }),
    )
    .await;
    let png_sc = &shot_png["result"]["structuredContent"];
    let png_bytes = BASE64
        .decode(png_sc["data_base64"].as_str().unwrap())
        .unwrap();
    let decoder = png::Decoder::new(Cursor::new(&png_bytes));
    let info = decoder.read_info().unwrap();
    assert!(info.info().width > 100 && info.info().height > 100);
    assert!(
        png_sc["text_preview"]
            .as_str()
            .unwrap()
            .contains("GREEN_TABLE")
    );

    let shot_webp = mcp_tool(
        &client,
        &base,
        &gw.token,
        16,
        "screenshot",
        serde_json::json!({
            "session_id": session_id,
            "pane_id": pane2,
            "theme": "light",
            "format": "webp",
            "include_text_preview": false
        }),
    )
    .await;
    let webp_bytes = BASE64
        .decode(
            shot_webp["result"]["structuredContent"]["data_base64"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
    assert!(webp_bytes.starts_with(b"RIFF"));

    // Verify P2 geometry did not change from snapshot/screenshot
    let topo3_res = mcp_tool(
        &client,
        &base,
        &gw.token,
        17,
        "get_topology",
        serde_json::json!({ "session_id": session_id }),
    )
    .await;
    let topo3: Topology =
        serde_json::from_value(topo3_res["result"]["structuredContent"].clone()).unwrap();
    let p2_info_after = topo3.tabs[0]
        .panes
        .iter()
        .find(|p| u64::from(p.pane_id.0) == pane2)
        .unwrap();
    assert_eq!(p2_info_after.geometry, p2_info_before.geometry);

    // 10. Human-agent handoff over WebSocket on focused pane1
    let mut ws_req = format!("ws://{}/ws/session/{session_id}", gw.addr)
        .into_client_request()
        .unwrap();
    ws_req.headers_mut().insert(
        "Sec-WebSocket-Protocol",
        format!("zelcage.v1, bearer.{}", gw.token).parse().unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_req).await.unwrap();

    // MCP starts interactive prompt on pane1
    let prompt_res = mcp_tool(
        &client,
        &base,
        &gw.token,
        18,
        "run_command",
        serde_json::json!({
            "session_id": session_id,
            "pane_id": pane1,
            "command": "read -p 'Continue? [y/n] ' ans && echo \"HANDOFF_ACK:$ans\"",
            "wait": { "mode": "regex", "regex": "Continue\\? \\[y/n\\]", "timeout_ms": 5000 }
        }),
    )
    .await;
    assert_eq!(
        prompt_res["result"]["structuredContent"]["wait_status"],
        "matched"
    );

    // Human replies via WebSocket
    ws.send(WsMsg::Binary(b"y\r".to_vec().into()))
        .await
        .unwrap();
    // Drain at least one binary frame from PTY
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;

    let handoff = mcp_tool(
        &client,
        &base,
        &gw.token,
        19,
        "wait_for",
        serde_json::json!({
            "session_id": session_id,
            "pane_id": pane1,
            "wait": { "mode": "regex", "regex": "HANDOFF_ACK:y", "timeout_ms": 5000 }
        }),
    )
    .await;
    assert_eq!(
        handoff["result"]["structuredContent"]["wait_status"],
        "matched"
    );
    drop(ws);

    // 11. action: rename_pane, new_tab, close_tab, close_pane
    let _ = mcp_tool(
        &client,
        &base,
        &gw.token,
        20,
        "action",
        serde_json::json!({
            "session_id": session_id,
            "pane_id": pane2,
            "op": "rename_pane",
            "name": "renamed-p2"
        }),
    )
    .await;
    let new_tab = mcp_tool(
        &client,
        &base,
        &gw.token,
        21,
        "action",
        serde_json::json!({ "session_id": session_id, "op": "new_tab", "name": "extra-tab" }),
    )
    .await;
    let tab2 = new_tab["result"]["structuredContent"]["tab_id"]
        .as_u64()
        .unwrap();
    let _ = mcp_tool(
        &client,
        &base,
        &gw.token,
        22,
        "action",
        serde_json::json!({ "session_id": session_id, "tab_id": tab2, "op": "close_tab" }),
    )
    .await;
    let _ = mcp_tool(
        &client,
        &base,
        &gw.token,
        23,
        "action",
        serde_json::json!({ "session_id": session_id, "pane_id": pane2, "op": "close_pane" }),
    )
    .await;

    // 12. close_session & verify zero leftovers
    let closed = mcp_tool(
        &client,
        &base,
        &gw.token,
        24,
        "close_session",
        serde_json::json!({ "session_id": session_id }),
    )
    .await;
    assert_eq!(closed["result"]["structuredContent"]["closed"], true);
    assert!(gw.sessions.registry.is_empty());
    assert!(!gw.state_root.join("sockets").join(&session_id).exists());

    gw.stop().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[derive(Serialize)]
struct JwtClaims<'a> {
    sub: &'a str,
    iss: &'a str,
    aud: &'a str,
    exp: u64,
}

#[tokio::test]
#[ignore = "requires Linux bwrap, systemd-run --user, Landlock, and zellij"]
async fn mcp_oauth2_end_to_end() {
    let tag = &uuid::Uuid::now_v7().simple().to_string()[..8];
    let dir = std::env::temp_dir().join(format!("zco-{tag}"));
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let secret = b"e2e-oauth2-secret-key-32-bytes!!";
    let validator = OAuth2Validator::new(OAuth2Config {
        resource_url: "http://127.0.0.1/mcp".into(),
        issuer: "https://idp.example.test".into(),
        audience: "zelcage".into(),
        decoding_key: DecodingKey::from_secret(secret).unwrap(),
        algorithm: Algorithm::HS256,
        leeway_secs: 10,
        scopes_supported: vec!["mcp:tools".into()],
    });
    let gw = TestGateway::start(&dir, Some(McpAuth::OAuth2(Arc::new(validator)))).await;
    let base = format!("http://{}", gw.addr);
    let client = reqwest::Client::new();

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let jwt = encode(
        &Header::new(Algorithm::HS256),
        &JwtClaims {
            sub: "ci-agent",
            iss: "https://idp.example.test",
            aud: "zelcage",
            exp: now + 300,
        },
        &EncodingKey::from_secret(secret).unwrap(),
    )
    .unwrap();

    let created = mcp_tool(
        &client,
        &base,
        &jwt,
        1,
        "create_session",
        serde_json::json!({ "workspace": ws.to_str().unwrap() }),
    )
    .await;
    let sid = created["result"]["structuredContent"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = mcp_tool(
        &client,
        &base,
        &jwt,
        2,
        "close_session",
        serde_json::json!({ "session_id": sid }),
    )
    .await;

    gw.stop().await;
    let _ = std::fs::remove_dir_all(dir);
}
