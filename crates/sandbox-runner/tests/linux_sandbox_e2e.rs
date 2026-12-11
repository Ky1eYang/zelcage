#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::time::Duration;

use protocol::bridge::{BridgeData, BridgeResponse, WriteRequest};
use protocol::{EgressPolicy, NetworkMode, PaneId, SandboxPolicy, SessionId};
use sandbox_runner::spec::{SandboxSpec, resolve_workspace};
use sandbox_runner::{RunnerConfig, SandboxHandle, SandboxRunner, TermSize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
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
            encoding: protocol::DEFAULT_ENCODING.to_owned(),
            extra_path_entries: Vec::new(),
            extra_ro_mounts: Vec::new(),
            shared_dir: None,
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
            encoding: protocol::DEFAULT_ENCODING.to_owned(),
            extra_path_entries: Vec::new(),
            extra_ro_mounts: Vec::new(),
            shared_dir: None,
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
            encoding: protocol::DEFAULT_ENCODING.to_owned(),
            extra_path_entries: Vec::new(),
            extra_ro_mounts: Vec::new(),
            shared_dir: None,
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
            encoding: protocol::DEFAULT_ENCODING.to_owned(),
            extra_path_entries: Vec::new(),
            extra_ro_mounts: Vec::new(),
            shared_dir: None,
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
                ..SandboxPolicy::default()
            },
            size: TermSize {
                cols: 120,
                rows: 40,
            },
            encoding: protocol::DEFAULT_ENCODING.to_owned(),
            extra_path_entries: Vec::new(),
            extra_ro_mounts: Vec::new(),
            shared_dir: None,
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
        "(if command -v python3 >/dev/null 2>&1; then python3 -c 'b = bytearray(512*1024*1024); b[0]=1' 2>&1; else awk 'BEGIN{for(i=0;i<6000000;i++) a[i]=i\"xxxxxxxxxxxxxxxxxxxxxxxx\"}'; fi); printf '\\n__OOM_CONTAINED__\\n'",
        "__OOM_CONTAINED__",
    )
    .await;
    assert!(
        oom.lines().any(|l| l.trim() == "__OOM_CONTAINED__"),
        "oom out:\n{oom}"
    );

    // Step 2: Fork burst beyond tasks_max=64: bash hits fork limit; wait via host-side
    // cgroup stats until the temporary children finish before running dump-screen.
    let baseline_pids = handle.stats().await.unwrap().pids_current;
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
    tokio::time::sleep(Duration::from_millis(1500)).await;
    for _ in 0..35 {
        if let Ok(st) = handle.stats().await
            && st.pids_current <= baseline_pids + 4
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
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
            encoding: protocol::DEFAULT_ENCODING.to_owned(),
            extra_path_entries: Vec::new(),
            extra_ro_mounts: Vec::new(),
            shared_dir: None,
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

#[tokio::test]
#[ignore = "requires Linux bwrap, systemd-run --user, Landlock, and zellij"]
async fn test_restricted_egress_isolation() {
    let base = short_tmp("zce");
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let allowed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let allowed_port = allowed_listener.local_addr().unwrap().port();
    let allowed_srv = tokio::spawn(async move {
        while let Ok((mut s, _)) = allowed_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nALLOWED_OK")
                    .await;
            });
        }
    });

    let blocked_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let blocked_port = blocked_listener.local_addr().unwrap().port();
    let blocked_srv = tokio::spawn(async move {
        while let Ok((mut s, _)) = blocked_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\nBLOCKED_FAIL")
                    .await;
            });
        }
    });

    let runner = runner_for_test(base.join("state"), &base);
    let id = SessionId::parse(&uuid::Uuid::now_v7().simple().to_string()).unwrap();
    let mut handle = runner
        .spawn(SandboxSpec {
            session_id: id,
            workspace: resolve_workspace(runner.config(), ws.to_str().unwrap())
                .await
                .unwrap(),
            policy: SandboxPolicy {
                network_mode: Some(NetworkMode::RestrictedEgress),
                egress_policy: Some(EgressPolicy {
                    allow_public_internet: true,
                    allow_loopback_ports: vec![allowed_port],
                    ..EgressPolicy::default()
                }),
                ..SandboxPolicy::default()
            },
            size: TermSize {
                cols: 200,
                rows: 40,
            },
            encoding: protocol::DEFAULT_ENCODING.to_owned(),
            extra_path_entries: Vec::new(),
            extra_ro_mounts: Vec::new(),
            shared_dir: None,
        })
        .await
        .expect("spawn restricted_egress sandbox");

    let pane = first_pane(&handle).await;
    let cmd = format!(
        "R1=$((exec 3<>/dev/tcp/127.0.0.1/{allowed_port}) 2>/dev/null && echo OPEN || echo BLOCKED); \
         R2=$(curl -sS --max-time 5 http://127.0.0.1:{allowed_port}/ || echo ERR); \
         R3=$(curl -sS --max-time 5 http://host.zelcage.internal:{allowed_port}/ || echo ERR); \
         R4=$(curl -sS --max-time 5 -o /dev/null -w '%{{http_code}}' http://127.0.0.1:{blocked_port}/ || echo ERR); \
         R5=$(curl -sS --max-time 5 -o /dev/null -w '%{{http_code}}' http://192.168.1.1/ || echo ERR); \
         R6=$(curl -sS --max-time 5 -o /dev/null -w '%{{http_code}}' http://10.0.0.1/ || echo ERR); \
         R7=$(curl -sS --max-time 5 -o /dev/null -w '%{{http_code}}' http://169.254.169.254/latest/meta-data/ || echo ERR); \
         R8=$(curl -sS --max-time 5 --proxy \"$ALL_PROXY\" http://127.0.0.1:{allowed_port}/ || echo ERR); \
         R9=$(curl -sS --max-time 5 --proxy \"$ALL_PROXY\" http://169.254.169.254/ >/dev/null 2>&1 && echo OPEN || echo BLOCKED); \
         R10=$(curl -sS --max-time 5 -o /dev/null -w '%{{http_code}}' 'http://[::ffff:169.254.169.254]/' || echo ERR); \
         R11=$(curl -sS --max-time 5 -o /dev/null -w '%{{http_code}}' 'http://[::169.254.169.254]/' || echo ERR); \
         R12=$(curl -sS --max-time 5 -o /dev/null -w '%{{http_code}}' 'http://[2002:a9fe:a9fe::1]/' || echo ERR); \
         printf '\\nEGRESS_RES:%s:%s:%s:%s:%s:%s:%s:%s:%s:%s:%s:%s\\n' \"$R1\" \"$R2\" \"$R3\" \"$R4\" \"$R5\" \"$R6\" \"$R7\" \"$R8\" \"$R9\" \"$R10\" \"$R11\" \"$R12\""
    );
    let out = run_and_dump(&handle, pane, &cmd, "EGRESS_RES:").await;

    handle.destroy().await.unwrap();
    allowed_srv.abort();
    blocked_srv.abort();

    let result_line = out
        .lines()
        .find(|l| l.trim_start().starts_with("EGRESS_RES:"))
        .unwrap_or_else(|| panic!("missing EGRESS_RES line in:\n{out}"));
    assert_eq!(
        result_line.trim(),
        "EGRESS_RES:BLOCKED:ALLOWED_OK:ALLOWED_OK:403:403:403:403:ALLOWED_OK:BLOCKED:403:403:403",
        "unexpected egress isolation result in:\n{out}"
    );
    let _ = std::fs::remove_dir_all(base);
}

#[tokio::test]
#[ignore = "requires Linux bwrap, systemd-run --user, Landlock, and zellij"]
async fn test_terminal_encoding_transcoding_and_hotswitch() {
    let base = short_tmp("zcenc");
    let ws_gbk = base.join("ws_gbk");
    let ws_dyn = base.join("ws_dyn");
    std::fs::create_dir_all(&ws_gbk).unwrap();
    std::fs::create_dir_all(&ws_dyn).unwrap();

    let runner = runner_for_test(base.join("state"), &base);
    assert_session_gbk_roundtrip(&runner, &ws_gbk).await;
    assert_dynamic_hotswitch_and_sigint(&runner, &ws_dyn).await;
    let _ = std::fs::remove_dir_all(base);
}

async fn assert_session_gbk_roundtrip(runner: &SandboxRunner, ws_gbk: &std::path::Path) {
    let id_gbk = SessionId::parse(&uuid::Uuid::now_v7().simple().to_string()).unwrap();
    let mut handle_gbk = runner
        .spawn(SandboxSpec {
            session_id: id_gbk,
            workspace: resolve_workspace(runner.config(), ws_gbk.to_str().unwrap())
                .await
                .unwrap(),
            policy: SandboxPolicy::default(),
            size: TermSize {
                cols: 160,
                rows: 40,
            },
            encoding: "gbk".to_owned(),
            extra_path_entries: Vec::new(),
            extra_ro_mounts: Vec::new(),
            shared_dir: None,
        })
        .await
        .expect("spawn gbk sandbox");

    let gbk_pane = first_pane(&handle_gbk).await;
    let out_gbk = run_and_dump(
        &handle_gbk,
        gbk_pane,
        "printf '\\n\\xd6\\xd0\\xce\\xc4_GBK_OK\\n'",
        "中文_GBK_OK",
    )
    .await;
    assert!(
        out_gbk.lines().any(|l| l.trim() == "中文_GBK_OK"),
        "expected UTF-8 decoded GBK output, got:\n{out_gbk}"
    );
    assert!(
        !out_gbk.contains('\u{FFFD}'),
        "unexpected U+FFFD in GBK output:\n{out_gbk}"
    );

    handle_gbk
        .ctl()
        .write(&WriteRequest {
            pane_id: gbk_pane,
            text: Some("IFS= read -r l; printf '\\nIN_HEX:%s\\n' \"$(printf '%s' \"$l\" | od -An -tx1 | tr -d ' \\n')\"\n".into()),
            bytes: None,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let out_in = run_and_dump(&handle_gbk, gbk_pane, "中文", "IN_HEX:").await;
    assert!(
        out_in.lines().any(|l| l.trim() == "IN_HEX:d6d0cec4"),
        "expected UTF-8->GBK encoded input hex, got:\n{out_in}"
    );
    handle_gbk.destroy().await.unwrap();
}

#[allow(clippy::too_many_lines)]
async fn assert_dynamic_hotswitch_and_sigint(runner: &SandboxRunner, ws_dyn: &std::path::Path) {
    let id_dyn = SessionId::parse(&uuid::Uuid::now_v7().simple().to_string()).unwrap();
    let mut handle_dyn = runner
        .spawn(SandboxSpec {
            session_id: id_dyn,
            workspace: resolve_workspace(runner.config(), ws_dyn.to_str().unwrap())
                .await
                .unwrap(),
            policy: SandboxPolicy::default(),
            size: TermSize {
                cols: 160,
                rows: 40,
            },
            encoding: protocol::DEFAULT_ENCODING.to_owned(),
            extra_path_entries: Vec::new(),
            extra_ro_mounts: Vec::new(),
            shared_dir: None,
        })
        .await
        .expect("spawn utf-8 sandbox");

    let dyn_pane = first_pane(&handle_dyn).await;
    let out_sjis = run_and_dump(
        &handle_dyn,
        dyn_pane,
        "zc-enc shift_jis sh -c \"printf '\\n\\x93\\xfa\\x96\\x7b\\x8c\\xea_SJIS_OK\\n'\"",
        "日本語_SJIS_OK",
    )
    .await;
    assert!(
        out_sjis.lines().any(|l| l.trim() == "日本語_SJIS_OK"),
        "expected Shift_JIS wrapper output, got:\n{out_sjis}"
    );

    let _ = run_and_dump(
        &handle_dyn,
        dyn_pane,
        "export ZELCAGE_ENCODING=gbk; printf '\\n__ENC_SET__\\n'",
        "__ENC_SET__",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    let out_hot = run_and_dump(
        &handle_dyn,
        dyn_pane,
        "printf '\\n\\xd6\\xd0\\xce\\xc4_HOT_OK\\n'",
        "中文_HOT_OK",
    )
    .await;
    assert!(
        out_hot.lines().any(|l| l.trim() == "中文_HOT_OK"),
        "expected hot-switched GBK output, got:\n{out_hot}"
    );

    let _ = run_and_dump(
        &handle_dyn,
        dyn_pane,
        "unset ZELCAGE_ENCODING; printf '\\n__ENC_UNSET__\\n'",
        "__ENC_UNSET__",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    let out_utf8 = run_and_dump(
        &handle_dyn,
        dyn_pane,
        "printf '\\n回退UTF8_OK\\n'",
        "回退UTF8_OK",
    )
    .await;
    assert!(
        out_utf8.lines().any(|l| l.trim() == "回退UTF8_OK"),
        "expected reverted UTF-8 output, got:\n{out_utf8}"
    );

    handle_dyn
        .ctl()
        .write(&WriteRequest {
            pane_id: dyn_pane,
            text: Some("sleep 30\n".into()),
            bytes: None,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    handle_dyn
        .ctl()
        .write(&WriteRequest {
            pane_id: dyn_pane,
            text: None,
            bytes: Some(vec![0x03]),
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let out_sig = run_and_dump(
        &handle_dyn,
        dyn_pane,
        "printf '\\n__SIGINT_OK__\\n'",
        "__SIGINT_OK__",
    )
    .await;
    assert!(
        out_sig.lines().any(|l| l.trim() == "__SIGINT_OK__"),
        "Ctrl+C did not interrupt foreground sleep inside zc-shell:\n{out_sig}"
    );

    handle_dyn.destroy().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Linux bwrap, systemd-run --user, Landlock, and zellij"]
async fn test_restricted_egress_zero_exposure() {
    let base = short_tmp("zczero");
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let loop_srv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let loop_port = loop_srv_listener.local_addr().unwrap().port();
    let loop_srv = tokio::spawn(async move {
        while let Ok((mut s, _)) = loop_srv_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                    )
                    .await;
            });
        }
    });

    let runner = runner_for_test(base.join("state"), &base);
    let id = SessionId::parse(&uuid::Uuid::now_v7().simple().to_string()).unwrap();
    let net_dir = runner.paths(&id).net_dir;
    let mut handle = runner
        .spawn(SandboxSpec {
            session_id: id,
            workspace: resolve_workspace(runner.config(), ws.to_str().unwrap())
                .await
                .unwrap(),
            policy: SandboxPolicy {
                network_mode: Some(NetworkMode::RestrictedEgress),
                egress_policy: Some(EgressPolicy {
                    allow_public_internet: true,
                    allow_loopback_ports: Vec::new(),
                    deny_cidrs: Vec::new(),
                }),
                ..SandboxPolicy::default()
            },
            size: TermSize {
                cols: 200,
                rows: 40,
            },
            encoding: protocol::DEFAULT_ENCODING.to_owned(),
            extra_path_entries: Vec::new(),
            extra_ro_mounts: Vec::new(),
            shared_dir: None,
        })
        .await
        .expect("spawn zero-exposure restricted_egress sandbox");

    let pane = first_pane(&handle).await;
    let host_ip_probe = sandbox_runner::egress::discover_host_non_loopback_ips()
        .into_iter()
        .find(std::net::IpAddr::is_ipv4)
        .map_or_else(|| "NONE".to_owned(), |ip| ip.to_string());

    let inspect_cmd = format!(
        "NS_CNT=$(grep -vcE '^[[:space:]]*(#|$)' /etc/resolv.conf || true); \
         HOSTS_OK=$(grep -q '^127\\.0\\.0\\.1 localhost$' /etc/hosts && [ \"$(wc -l < /etc/hosts)\" -le 2 ] && echo YES || echo NO); \
         NEIGH_CNT=$( (ip neigh 2>/dev/null || true) | sed '/^[[:space:]]*$/d' | wc -l ); \
         ROUTE_CNT=$( (ip route 2>/dev/null || true) | sed '/^[[:space:]]*$/d' | wc -l ); \
         PROXY_OK=$(case \"${{HTTP_PROXY:-}}\" in http://127.0.0.1:*) echo YES;; *) echo NO;; esac); \
         HOST_CODE=$(if [ \"{host_ip_probe}\" = NONE ]; then echo SKIP; else curl -sS --max-time 5 -o /dev/null -w '%{{http_code}}' \"http://{host_ip_probe}:80/\" || echo ERR; fi); \
         INIT_LOOP=$(curl -sS --max-time 5 -o /dev/null -w '%{{http_code}}' \"http://host.zelcage.internal:{loop_port}/\" || echo ERR); \
         printf '\\nZERO_RES:%s|%s|%s|%s|%s|%s|%s\\n' \"$NS_CNT\" \"$HOSTS_OK\" \"$NEIGH_CNT\" \"$ROUTE_CNT\" \"$PROXY_OK\" \"$HOST_CODE\" \"$INIT_LOOP\""
    );
    let out1 = run_and_dump(&handle, pane, &inspect_cmd, "ZERO_RES:").await;
    let line1 = out1
        .lines()
        .find(|l| l.trim_start().starts_with("ZERO_RES:"))
        .unwrap_or_else(|| panic!("missing ZERO_RES line in:\n{out1}"));
    let expected_host_code = if host_ip_probe == "NONE" {
        "SKIP"
    } else {
        "403"
    };
    assert_eq!(
        line1.trim(),
        format!("ZERO_RES:0|YES|0|0|YES|{expected_host_code}|403"),
        "unexpected zero-exposure check output:\n{out1}"
    );

    assert_hot_update_roundtrip(&handle, pane, loop_port).await;

    handle.destroy().await.unwrap();
    loop_srv.abort();
    assert!(!net_dir.exists(), "net dir not removed on destroy");
    let _ = std::fs::remove_dir_all(base);
}

async fn assert_hot_update_roundtrip(handle: &SandboxHandle, pane: PaneId, loop_port: u16) {
    handle
        .update_egress_policy(&EgressPolicy {
            allow_public_internet: true,
            allow_loopback_ports: vec![loop_port],
            deny_cidrs: Vec::new(),
        })
        .expect("hot-update allow loop_port");
    let allow_cmd = format!(
        "CODE=$(curl -sS --max-time 5 -o /dev/null -w '%{{http_code}}' \"http://host.zelcage.internal:{loop_port}/\" || echo ERR); \
         printf '\\nHOT_ALLOW:%s\\n' \"$CODE\""
    );
    let out2 = run_and_dump(handle, pane, &allow_cmd, "HOT_ALLOW:").await;
    assert!(
        out2.lines().any(|l| l.trim() == "HOT_ALLOW:200"),
        "expected HOT_ALLOW:200, got:\n{out2}"
    );

    handle
        .update_egress_policy(&EgressPolicy::default())
        .expect("hot-update revoke loop_port");
    let deny_cmd = format!(
        "CODE=$(curl -sS --max-time 5 -o /dev/null -w '%{{http_code}}' \"http://host.zelcage.internal:{loop_port}/\" || echo ERR); \
         printf '\\nHOT_DENY:%s\\n' \"$CODE\""
    );
    let out3 = run_and_dump(handle, pane, &deny_cmd, "HOT_DENY:").await;
    assert!(
        out3.lines().any(|l| l.trim() == "HOT_DENY:403"),
        "expected HOT_DENY:403, got:\n{out3}"
    );
}
