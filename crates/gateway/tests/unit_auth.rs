#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gateway::auth::{
    BearerToken, McpAuth, OAuth2Config, OAuth2Validator, ProtectedResourceMetadata,
};
use gateway::db::SessionDb;
use gateway::registry::Registry;
use gateway::render_pool::RenderPool;
use gateway::routes::router;
use gateway::session::SessionManager;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, encode};
use reqwest::StatusCode;
use sandbox_runner::{RunnerConfig, SandboxRunner};
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

fn dummy_runner_cfg(dir: &std::path::Path) -> RunnerConfig {
    RunnerConfig {
        state_root: dir.join("state"),
        zellij_bin: PathBuf::from("/usr/bin/true"),
        init_bin: PathBuf::from("/usr/bin/true"),
        plugin_wasm: PathBuf::from("/dev/null"),
        shell: PathBuf::from("/bin/bash"),
        slice: "zelcage.slice".into(),
        workspace_root: dir.to_path_buf(),
        allowed_workspace_roots: vec![dir.to_path_buf()],
        denied_paths: Vec::new(),
        systemd_run: PathBuf::from("/usr/bin/true"),
        systemctl: PathBuf::from("/usr/bin/true"),
        bwrap: PathBuf::from("/usr/bin/true"),
        spawn_timeout: Duration::from_secs(5),
        ctl_timeout: Duration::from_secs(5),
        ctl_concurrency: 4,
        die_with_parent: true,
        recordings_dir: dir.join("recordings"),
        max_recording_bytes: sandbox_runner::DEFAULT_MAX_RECORDING_BYTES,
        agg_bin: None,
        agg_font_family: None,
        agg_font_dir: None,
    }
}

async fn spawn_test_server(
    mcp_auth: McpAuth,
    dir: &std::path::Path,
) -> (SocketAddr, CancellationToken) {
    spawn_test_server_opts(
        Some(BearerToken::new("top-secret-token")),
        mcp_auth,
        dir,
        &[],
    )
    .await
}

async fn spawn_test_server_with_cors(
    mcp_auth: McpAuth,
    dir: &std::path::Path,
    cors_origins: &[String],
) -> (SocketAddr, CancellationToken) {
    spawn_test_server_opts(
        Some(BearerToken::new("top-secret-token")),
        mcp_auth,
        dir,
        cors_origins,
    )
    .await
}

async fn spawn_test_server_opts(
    token: Option<BearerToken>,
    mcp_auth: McpAuth,
    dir: &std::path::Path,
    cors_origins: &[String],
) -> (SocketAddr, CancellationToken) {
    let db = SessionDb::open(&dir.join("gw.db")).await.unwrap();
    let tracker = TaskTracker::new();
    let shutdown = CancellationToken::new();
    let sessions = Arc::new(SessionManager::new(
        SandboxRunner::new(dummy_runner_cfg(dir)),
        db,
        Arc::new(Registry::default()),
        RenderPool::new(1),
        tracker,
        shutdown.clone(),
    ));
    let app = router(&sessions, token, mcp_auth, None, cors_origins);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(stop.cancelled_owned())
            .await;
    });
    (addr, shutdown)
}

#[derive(Serialize)]
struct Claims<'a> {
    sub: &'a str,
    iss: &'a str,
    aud: &'a str,
    exp: u64,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn mcp_init_body() -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "unit-test", "version": "0.1.0" }
        }
    })
}

#[tokio::test]
async fn bearer_auth_enforced_across_api_ws_and_mcp() {
    let dir = std::env::temp_dir().join(format!("zc-auth1-{}", uuid::Uuid::now_v7().simple()));
    let (addr, shutdown) =
        spawn_test_server(McpAuth::Bearer(BearerToken::new("top-secret-token")), &dir).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    assert_eq!(
        client
            .get(format!("{base}/healthz"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Dashboard API
    assert_eq!(
        client
            .get(format!("{base}/api/sessions"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(format!("{base}/api/sessions"))
            .bearer_auth("wrong")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(format!("{base}/api/sessions"))
            .bearer_auth("top-secret-token")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // WebSocket upgrade rejected without valid token
    assert_eq!(
        client
            .get(format!(
                "{base}/ws/session/0193a1b2c3d47e8f9a0b1c2d3e4f5a6b"
            ))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // OAuth2 metadata disabled in Bearer mode
    assert_eq!(
        client
            .get(format!("{base}/.well-known/oauth-protected-resource"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    // MCP endpoint
    assert_eq!(
        client
            .post(format!("{base}/mcp"))
            .header("Accept", "application/json, text/event-stream")
            .json(&mcp_init_body())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let ok_mcp = client
        .post(format!("{base}/mcp"))
        .bearer_auth("top-secret-token")
        .header("Accept", "application/json, text/event-stream")
        .json(&mcp_init_body())
        .send()
        .await
        .unwrap();
    assert_eq!(ok_mcp.status(), StatusCode::OK);

    shutdown.cancel();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn oauth2_jwt_validation_and_metadata() {
    let dir = std::env::temp_dir().join(format!("zc-auth2-{}", uuid::Uuid::now_v7().simple()));
    let secret = b"oauth2-test-hmac-secret-32-bytes!";
    let validator = OAuth2Validator::new(OAuth2Config {
        resource_url: "http://127.0.0.1:7681/mcp".into(),
        issuer: "https://auth.example.test".into(),
        audience: "zelcage-mcp".into(),
        decoding_key: DecodingKey::from_secret(secret).unwrap(),
        algorithm: Algorithm::HS256,
        leeway_secs: 0,
        scopes_supported: vec!["mcp:tools".into()],
    });
    let (addr, shutdown) = spawn_test_server(McpAuth::OAuth2(Arc::new(validator)), &dir).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let meta_res = client
        .get(format!("{base}/.well-known/oauth-protected-resource"))
        .send()
        .await
        .unwrap();
    assert_eq!(meta_res.status(), StatusCode::OK);
    let meta: ProtectedResourceMetadata = meta_res.json().await.unwrap();
    assert_eq!(meta.resource, "http://127.0.0.1:7681/mcp");
    assert_eq!(
        meta.authorization_servers,
        vec!["https://auth.example.test"]
    );

    let enc = EncodingKey::from_secret(secret).unwrap();
    let valid_jwt = encode(
        &Header::new(Algorithm::HS256),
        &Claims {
            sub: "agent-1",
            iss: "https://auth.example.test",
            aud: "zelcage-mcp",
            exp: now_secs() + 300,
        },
        &enc,
    )
    .unwrap();
    let expired_jwt = encode(
        &Header::new(Algorithm::HS256),
        &Claims {
            sub: "agent-1",
            iss: "https://auth.example.test",
            aud: "zelcage-mcp",
            exp: now_secs().saturating_sub(60),
        },
        &enc,
    )
    .unwrap();
    let wrong_aud_jwt = encode(
        &Header::new(Algorithm::HS256),
        &Claims {
            sub: "agent-1",
            iss: "https://auth.example.test",
            aud: "other-service",
            exp: now_secs() + 300,
        },
        &enc,
    )
    .unwrap();

    for bad in [&expired_jwt, &wrong_aud_jwt, &"not-a-jwt".to_owned()] {
        let resp = client
            .post(format!("{base}/mcp"))
            .bearer_auth(bad)
            .header("Accept", "application/json, text/event-stream")
            .json(&mcp_init_body())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    let ok_resp = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&valid_jwt)
        .header("Accept", "application/json, text/event-stream")
        .json(&mcp_init_body())
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);

    shutdown.cancel();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn cors_preflight_allows_configured_origin_and_mcp_headers() {
    let dir = std::env::temp_dir().join(format!("zc-cors-{}", uuid::Uuid::now_v7().simple()));
    let origin = "https://app.zhihou.site";
    let (addr, shutdown) = spawn_test_server_with_cors(
        McpAuth::Bearer(BearerToken::new("top-secret-token")),
        &dir,
        &[origin.to_owned()],
    )
    .await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // Browser preflight must succeed without Authorization and allow PNA + MCP headers.
    let preflight = client
        .request(reqwest::Method::OPTIONS, format!("{base}/mcp"))
        .header("Origin", origin)
        .header("Access-Control-Request-Method", "POST")
        .header(
            "Access-Control-Request-Headers",
            "authorization,content-type,mcp-method,mcp-protocol-version",
        )
        .header("Access-Control-Request-Private-Network", "true")
        .send()
        .await
        .unwrap();
    assert_eq!(preflight.status(), StatusCode::OK);
    assert_eq!(
        preflight
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some(origin)
    );
    assert_eq!(
        preflight
            .headers()
            .get("access-control-allow-private-network")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );
    let allow_headers = preflight
        .headers()
        .get("access-control-allow-headers")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    for expected in [
        "authorization",
        "content-type",
        "mcp-method",
        "mcp-protocol-version",
    ] {
        assert!(
            allow_headers.contains(expected),
            "missing `{expected}` in `{allow_headers}`"
        );
    }

    // Disallowed origin gets no Access-Control-Allow-Origin header.
    let other_preflight = client
        .request(reqwest::Method::OPTIONS, format!("{base}/mcp"))
        .header("Origin", "https://evil.example")
        .header("Access-Control-Request-Method", "POST")
        .send()
        .await
        .unwrap();
    assert!(
        other_preflight
            .headers()
            .get("access-control-allow-origin")
            .is_none()
    );

    // Authenticated cross-origin POST /mcp carries CORS allow + expose headers.
    let post_resp = client
        .post(format!("{base}/mcp"))
        .header("Origin", origin)
        .bearer_auth("top-secret-token")
        .header("Accept", "application/json, text/event-stream")
        .json(&mcp_init_body())
        .send()
        .await
        .unwrap();
    assert_eq!(post_resp.status(), StatusCode::OK);
    assert_eq!(
        post_resp
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some(origin)
    );

    shutdown.cancel();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn cors_wildcard_and_none_behavior() {
    let dir1 = std::env::temp_dir().join(format!("zc-cors-any-{}", uuid::Uuid::now_v7().simple()));
    let (addr1, stop1) = spawn_test_server_with_cors(
        McpAuth::Bearer(BearerToken::new("top-secret-token")),
        &dir1,
        &["*".to_owned()],
    )
    .await;
    let client = reqwest::Client::new();

    let any_preflight = client
        .request(reqwest::Method::OPTIONS, format!("http://{addr1}/mcp"))
        .header("Origin", "https://any.example.test")
        .header("Access-Control-Request-Method", "POST")
        .header("Access-Control-Request-Private-Network", "true")
        .send()
        .await
        .unwrap();
    assert_eq!(any_preflight.status(), StatusCode::OK);
    assert_eq!(
        any_preflight
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("*")
    );
    assert_eq!(
        any_preflight
            .headers()
            .get("access-control-allow-private-network")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );
    stop1.cancel();
    let _ = std::fs::remove_dir_all(dir1);

    let dir2 = std::env::temp_dir().join(format!("zc-cors-none-{}", uuid::Uuid::now_v7().simple()));
    let (addr2, stop2) = spawn_test_server_with_cors(
        McpAuth::Bearer(BearerToken::new("top-secret-token")),
        &dir2,
        &["none".to_owned()],
    )
    .await;
    let none_preflight = client
        .request(reqwest::Method::OPTIONS, format!("http://{addr2}/mcp"))
        .header("Origin", "https://any.example.test")
        .header("Access-Control-Request-Method", "POST")
        .send()
        .await
        .unwrap();
    assert_eq!(none_preflight.status(), StatusCode::UNAUTHORIZED);
    assert!(
        none_preflight
            .headers()
            .get("access-control-allow-origin")
            .is_none()
    );
    stop2.cancel();
    let _ = std::fs::remove_dir_all(dir2);
}

#[tokio::test]
async fn no_token_mode_allows_unauthenticated_api_ws_and_mcp() {
    let dir = std::env::temp_dir().join(format!("zc-notok-{}", uuid::Uuid::now_v7().simple()));
    let (addr, shutdown) =
        spawn_test_server_opts(None, McpAuth::None, &dir, &["*".to_owned()]).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let info: serde_json::Value = client
        .get(format!("{base}/api/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["auth_required"], serde_json::json!(false));

    let sessions_resp = client
        .get(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap();
    assert_eq!(sessions_resp.status(), StatusCode::OK);

    let mcp_resp = client
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .json(&mcp_init_body())
        .send()
        .await
        .unwrap();
    assert_eq!(mcp_resp.status(), StatusCode::OK);

    shutdown.cancel();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn network_settings_and_cors_patch_routes() {
    let dir = std::env::temp_dir().join(format!("zc-netrt-{}", uuid::Uuid::now_v7().simple()));
    let (addr, shutdown) = spawn_test_server_with_cors(
        McpAuth::Bearer(BearerToken::new("top-secret-token")),
        &dir,
        &["*".to_owned()],
    )
    .await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    assert_eq!(
        client
            .get(format!("{base}/api/settings/network"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    let put_resp = client
        .put(format!("{base}/api/settings/network"))
        .bearer_auth("top-secret-token")
        .json(&serde_json::json!({
            "default_network_mode": "restricted_egress",
            "egress_policy": {
                "allow_public_internet": true,
                "allow_loopback_ports": [3000],
                "deny_cidrs": ["203.0.113.0/24"]
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);
    let updated: serde_json::Value = put_resp.json().await.unwrap();
    assert_eq!(
        updated["default_network_mode"],
        serde_json::json!("restricted_egress")
    );
    assert_eq!(
        updated["egress_policy"]["allow_loopback_ports"],
        serde_json::json!([3000])
    );

    let info: serde_json::Value = client
        .get(format!("{base}/api/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        info["default_network_mode"],
        serde_json::json!("restricted_egress")
    );

    let preflight = client
        .request(
            reqwest::Method::OPTIONS,
            format!("{base}/api/sessions/0193a1b2c3d47e8f9a0b1c2d3e4f5a6b/network"),
        )
        .header("Origin", "http://127.0.0.1:5173")
        .header("Access-Control-Request-Method", "PATCH")
        .send()
        .await
        .unwrap();
    assert_eq!(preflight.status(), StatusCode::OK);
    let allow_methods = preflight
        .headers()
        .get("access-control-allow-methods")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(allow_methods.contains("PATCH"), "{allow_methods}");

    let missing_session = client
        .get(format!(
            "{base}/api/sessions/0193a1b2c3d47e8f9a0b1c2d3e4f5a6b/network"
        ))
        .bearer_auth("top-secret-token")
        .send()
        .await
        .unwrap();
    assert_eq!(missing_session.status(), StatusCode::NOT_FOUND);

    shutdown.cancel();
    let _ = std::fs::remove_dir_all(dir);
}
