#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::time::Duration;

use protocol::bridge::{BridgeData, BridgeResponse, WriteRequest};
use protocol::{PaneId, SandboxPolicy, SessionId};
use sandbox_runner::spec::{SandboxSpec, resolve_workspace};
use sandbox_runner::{RunnerConfig, SandboxHandle, SandboxRunner, TermSize};
use tokio::process::Command;

fn short_tmp(prefix: &str) -> PathBuf {
    let tag = &uuid::Uuid::now_v7().simple().to_string()[..8];
    std::env::temp_dir().join(format!("{prefix}-{tag}"))
}

fn runner_for_test(state_root: PathBuf, extra_root: &std::path::Path) -> SandboxRunner {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let plugin = repo
        .join("target/wasm32-wasip1/release-wasm/zellij-bridge-plugin.wasm")
        .canonicalize()
        .expect("build zellij-bridge-plugin wasm before running ignored tests");
    let init = repo
        .join("target/debug/zelcage-sandbox-init")
        .canonicalize()
        .expect("build zelcage-sandbox-init before running ignored tests");
    let mut cfg = RunnerConfig::discover(plugin, init).expect("discover host tools");
    cfg.state_root = state_root;
    cfg.allowed_workspace_roots.push(
        extra_root
            .canonicalize()
            .unwrap_or_else(|_| extra_root.to_path_buf()),
    );
    SandboxRunner::new(cfg)
}

async fn first_pane(handle: &SandboxHandle) -> PaneId {
    let BridgeResponse::Ok {
        data: BridgeData::Topology(topo),
    } = handle.ctl().topology().await.expect("topology")
    else {
        panic!("unexpected topology response");
    };
    topo.tabs[0].panes[0].pane_id
}

async fn run_and_dump(handle: &SandboxHandle, pane: PaneId, cmd: &str, marker: &str) -> String {
    handle
        .ctl()
        .write(&WriteRequest {
            pane_id: pane,
            text: Some(format!("{cmd}\n")),
            bytes: None,
        })
        .await
        .expect("write");
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let out = handle
            .ctl()
            .dump_screen(pane, false, false)
            .await
            .expect("dump");
        // Match only a line starting with `marker` (never the typed command echo).
        if out.lines().any(|l| l.trim_start().starts_with(marker)) {
            return out;
        }
    }
    handle
        .ctl()
        .dump_screen(pane, false, false)
        .await
        .expect("dump")
}

#[tokio::test]
#[ignore = "requires Linux bwrap, systemd-run --user, Landlock, and zellij"]
async fn test_filesystem_isolation() {
    let base = short_tmp("zcf");
    let ws = base.join("ws");
    let outside = base.join("outside-secret.txt");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(&outside, "HOST_SECRET_DO_NOT_READ").unwrap();

    let runner = runner_for_test(base.join("state"), &base);
    let id = SessionId::parse(&uuid::Uuid::now_v7().simple().to_string()).unwrap();
    let mut handle = runner
        .spawn(SandboxSpec {
            session_id: id,
            workspace: resolve_workspace(runner.config(), ws.to_str().unwrap())
                .await
                .unwrap(),
            policy: SandboxPolicy::default(),
            size: TermSize {
                cols: 120,
                rows: 40,
            },
        })
        .await
        .expect("spawn sandbox");

    let pane = first_pane(&handle).await;
    let out = run_and_dump(
        &handle,
        pane,
        &format!(
            "ls ~/.ssh 2>&1 | head -1; cat {} 2>&1; touch /usr/zelcage_ro_test 2>&1; echo OK > {}/ok.txt && cat {}/ok.txt; echo __FS_DONE__",
            outside.display(),
            ws.display(),
            ws.display()
        ),
        "__FS_DONE__",
    )
    .await;

    handle.destroy().await.unwrap();
    assert!(out.contains("No such file or directory"), "out:\n{out}");
    assert!(!out.contains("HOST_SECRET_DO_NOT_READ"), "out:\n{out}");
    assert!(
        out.contains("Read-only")
            || out.contains("Permission denied")
            || out.contains("cannot touch"),
        "out:\n{out}"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("ok.txt")).unwrap().trim(),
        "OK"
    );
    let _ = std::fs::remove_dir_all(base);
}

#[tokio::test]
#[ignore = "requires Linux bwrap, systemd-run --user, Landlock, and zellij"]
async fn test_network_isolation() {
    let base = short_tmp("zcn");
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let runner = runner_for_test(base.join("state"), &base);
    let id = SessionId::parse(&uuid::Uuid::now_v7().simple().to_string()).unwrap();
    let mut handle = runner
        .spawn(SandboxSpec {
            session_id: id,
            workspace: resolve_workspace(runner.config(), ws.to_str().unwrap())
                .await
                .unwrap(),
            policy: SandboxPolicy {
                network_enabled: false,
                ..SandboxPolicy::default()
            },
            size: TermSize {
                cols: 120,
                rows: 40,
            },
        })
        .await
        .expect("spawn sandbox");

    let pane = first_pane(&handle).await;
    let out = run_and_dump(
        &handle,
        pane,
        &format!(
            "(exec 3<>/dev/tcp/127.0.0.1/{port}) 2>/dev/null && printf '\\nNET_%s\\n' OPEN || printf '\\nNET_%s\\n' BLOCKED"
        ),
        "NET_",
    )
    .await;

    handle.destroy().await.unwrap();
    assert!(
        out.lines().any(|l| l.trim() == "NET_BLOCKED"),
        "expected network isolation, got:\n{out}"
    );
    assert!(
        !out.lines().any(|l| l.trim() == "NET_OPEN"),
        "unexpected open connection:\n{out}"
    );
    let _ = std::fs::remove_dir_all(base);
}

#[tokio::test]
#[ignore = "requires Linux bwrap, systemd-run --user, Landlock, and zellij"]
async fn test_cross_session_isolation() {
    let base = short_tmp("zci");
    let ws_a = base.join("ws_a");
    let ws_b = base.join("ws_b");
    std::fs::create_dir_all(&ws_a).unwrap();
    std::fs::create_dir_all(&ws_b).unwrap();

    let runner = runner_for_test(base.join("state"), &base);
    let id_a = SessionId::parse(&uuid::Uuid::now_v7().simple().to_string()).unwrap();
    let id_b = SessionId::parse(&uuid::Uuid::now_v7().simple().to_string()).unwrap();

    let mut handle_a = runner
        .spawn(SandboxSpec {
            session_id: id_a.clone(),
            workspace: resolve_workspace(runner.config(), ws_a.to_str().unwrap())
                .await
                .unwrap(),
            policy: SandboxPolicy::default(),
            size: TermSize {
                cols: 120,
                rows: 40,
            },
        })
        .await
        .unwrap();
    let mut handle_b = runner
        .spawn(SandboxSpec {
            session_id: id_b.clone(),
            workspace: resolve_workspace(runner.config(), ws_b.to_str().unwrap())
                .await
                .unwrap(),
            policy: SandboxPolicy::default(),
            size: TermSize {
                cols: 120,
                rows: 40,
            },
        })
        .await
        .unwrap();

    let pane_a = first_pane(&handle_a).await;
    let b_sock = runner.paths(&id_b).socket_dir;
    let ls_out_file = ws_a.join("zellij_ls.txt");
    let out = run_and_dump(
        &handle_a,
        pane_a,
        &format!(
            "zellij ls > {} 2>&1; ls {} 2>&1; echo __ISO_DONE__",
            ls_out_file.display(),
            b_sock.display()
        ),
        "__ISO_DONE__",
    )
    .await;

    handle_a.destroy().await.unwrap();
    handle_b.destroy().await.unwrap();

    let ls_out = std::fs::read_to_string(&ls_out_file).unwrap();
    assert!(
        !ls_out.contains(id_b.as_str()),
        "session A saw session B in zellij ls:\n{ls_out}"
    );
    assert!(
        out.contains("No such file or directory") || out.contains("Permission denied"),
        "out:\n{out}"
    );
    let _ = std::fs::remove_dir_all(base);
}

#[tokio::test]
#[ignore = "requires Linux bwrap, systemd-run --user, Landlock, and zellij"]
async fn test_cgroup_limits() {
    let base = short_tmp("zcg");
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let runner = runner_for_test(base.join("state"), &base);
    let id = SessionId::parse(&uuid::Uuid::now_v7().simple().to_string()).unwrap();
    let mut handle = runner
        .spawn(SandboxSpec {
            session_id: id,
            workspace: resolve_workspace(runner.config(), ws.to_str().unwrap())
                .await
                .unwrap(),
            policy: SandboxPolicy {
                memory_max_mb: 256,
                cpu_quota_percent: 200,
                tasks_max: 64,
                network_enabled: false,
            },
            size: TermSize {
                cols: 120,
                rows: 40,
            },
        })
        .await
        .unwrap();

    let stats = handle.stats().await.unwrap();
    assert_eq!(stats.memory_max, Some(256 * 1024 * 1024));

    let pane = first_pane(&handle).await;
    // Step 1: OOM in a child process (>256 MiB): child is killed, pane/gateway stays responsive.
    let oom = run_and_dump(
        &handle,
        pane,
        "(python3 -c 'b = bytearray(512*1024*1024); b[0]=1' 2>&1 || awk 'BEGIN{for(i=0;i<6000000;i++) a[i]=i\"xxxxxxxxxxxxxxxxxxxxxxxx\"}'); printf '\\n__OOM_CONTAINED__\\n'",
        "__OOM_CONTAINED__",
    )
    .await;
    assert!(
        oom.lines().any(|l| l.trim() == "__OOM_CONTAINED__"),
        "oom out:\n{oom}"
    );

    // Step 2: Fork burst beyond tasks_max=64: bash hits fork limit; wait for children
    // to finish before dumping so zellij can still accept our dump-screen client.
    handle
        .ctl()
        .write(&WriteRequest {
            pane_id: pane,
            text: Some(
                "for i in $(seq 1 90); do sleep 1 & done 2>fork.err; wait; grep -q . fork.err && printf '\\n__FORK_CAPPED__\\n' || printf '\\n__FORK_UNCAPPED__\\n'\n".into(),
            ),
            bytes: None,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let out = run_and_dump(
        &handle,
        pane,
        "printf '\\n__AFTER_FORK__\\n'",
        "__AFTER_FORK__",
    )
    .await;
    assert!(
        out.lines().any(|l| l.trim() == "__FORK_CAPPED__"),
        "expected tasks_max=64 fork error, got:\n{out}"
    );

    handle.destroy().await.unwrap();
    let _ = std::fs::remove_dir_all(base);
}

#[tokio::test]
#[ignore = "requires Linux bwrap, systemd-run --user, Landlock, and zellij"]
async fn test_destroy_cleans_orphans() {
    let base = short_tmp("zco");
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let runner = runner_for_test(base.join("state"), &base);
    let id = SessionId::parse(&uuid::Uuid::now_v7().simple().to_string()).unwrap();
    let sock_dir = runner.paths(&id).socket_dir;
    let tag = format!("zc_orphan_{}", id.as_str());

    let mut handle = runner
        .spawn(SandboxSpec {
            session_id: id,
            workspace: resolve_workspace(runner.config(), ws.to_str().unwrap())
                .await
                .unwrap(),
            policy: SandboxPolicy::default(),
            size: TermSize {
                cols: 120,
                rows: 40,
            },
        })
        .await
        .unwrap();

    let pane = first_pane(&handle).await;
    let out = run_and_dump(
        &handle,
        pane,
        &format!(
            "nohup bash -c 'sleep 3600; echo {tag}' >/dev/null 2>&1 & printf '\\n__BG_STARTED__\\n'"
        ),
        "__BG_STARTED__",
    )
    .await;
    assert!(
        out.lines().any(|l| l.trim() == "__BG_STARTED__"),
        "out:\n{out}"
    );

    // Confirm background process actually exists on host before destroy.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = Command::new("pgrep")
        .args(["-f", &tag])
        .output()
        .await
        .unwrap();
    assert!(
        before.status.success(),
        "background process not observed before destroy"
    );

    handle.destroy().await.unwrap();
    assert!(!sock_dir.exists(), "socket dir not removed");

    tokio::time::sleep(Duration::from_millis(200)).await;
    let after = Command::new("pgrep")
        .args(["-f", &tag])
        .output()
        .await
        .unwrap();
    assert!(!after.status.success(), "orphan process survived destroy()");
    let _ = std::fs::remove_dir_all(base);
}
