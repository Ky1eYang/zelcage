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
        allowed_workspace_roots: vec![dir.to_path_buf()],
        denied_paths: Vec::new(),
        systemd_run: PathBuf::from("/usr/bin/true"),
        systemctl: PathBuf::from("/usr/bin/true"),
        bwrap: PathBuf::from("/usr/bin/true"),
        spawn_timeout: Duration::from_secs(5),
        ctl_timeout: Duration::from_secs(5),
        ctl_concurrency: 4,
        die_with_parent: true,
    }
}

async fn spawn_test_server(
    mcp_auth: McpAuth,
    dir: &std::path::Path,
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
    let app = router(
        &sessions,
        BearerToken::new("top-secret-token"),
        mcp_auth,
        None,
    );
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
