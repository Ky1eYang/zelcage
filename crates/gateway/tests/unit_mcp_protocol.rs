#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gateway::auth::{BearerToken, McpAuth};
use gateway::db::SessionDb;
use gateway::registry::Registry;
use gateway::render_pool::RenderPool;
use gateway::routes::router;
use gateway::session::SessionManager;
use reqwest::StatusCode;
use rmcp::model::{Skill, SkillResources, validate_skills};
use sandbox_runner::{RunnerConfig, SandboxRunner};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

const TOKEN: &str = "top-secret-token";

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

async fn spawn_mcp_server(dir: &std::path::Path) -> (SocketAddr, CancellationToken) {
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
    let bearer = BearerToken::new(TOKEN);
    let app = router(
        &sessions,
        Some(bearer.clone()),
        McpAuth::Bearer(bearer),
        None,
        &[],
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

async fn rpc_call(
    client: &reqwest::Client,
    base: &str,
    id: u64,
    method: &str,
    params: Value,
) -> Value {
    let resp = client
        .post(format!("{base}/mcp"))
        .bearer_auth(TOKEN)
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "method `{method}` HTTP status"
    );
    resp.json().await.unwrap()
}

fn prop_description<'a>(schema: &'a Value, prop: &str) -> &'a str {
    let field = &schema["properties"][prop];
    if let Some(desc) = field["description"].as_str() {
        return desc;
    }
    if let Some(ref_path) = field["$ref"].as_str()
        && let Some(def_name) = ref_path.strip_prefix("#/$defs/")
        && let Some(desc) = schema["$defs"][def_name]["description"].as_str()
    {
        return desc;
    }
    ""
}

#[tokio::test]
async fn mcp_capabilities_skills_resources_prompts_and_schemas() {
    let dir = std::env::temp_dir().join(format!("zc-proto-{}", uuid::Uuid::now_v7().simple()));
    let (addr, shutdown) = spawn_mcp_server(&dir).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    verify_initialize(&client, &base).await;
    verify_tools_and_schemas(&client, &base).await;
    verify_skills(&client, &base).await;
    verify_resources(&client, &base).await;
    verify_prompts(&client, &base).await;

    shutdown.cancel();
    let _ = std::fs::remove_dir_all(dir);
}

async fn verify_initialize(client: &reqwest::Client, base: &str) {
    let init = rpc_call(
        client,
        base,
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "protocol-test", "version": "0.1.1" }
        }),
    )
    .await;
    let init_res = &init["result"];
    assert_eq!(init_res["serverInfo"]["name"], "zelcage");
    assert_eq!(init_res["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(init_res["capabilities"]["tools"].is_object());
    assert!(init_res["capabilities"]["prompts"].is_object());
    assert!(init_res["capabilities"]["resources"].is_object());
    assert_eq!(
        init_res["capabilities"]["extensions"]["io.modelcontextprotocol/skills"]["directoryRead"],
        json!(true)
    );
    let instructions = init_res["instructions"].as_str().unwrap();
    for needle in [
        "NO attach",
        "session_id",
        "pane_id",
        "tab_id",
        "wait",
        "timeout_ms <= 120000",
        "SnapshotData",
        "wait_status = \"timeout\"",
        "network_mode",
        "restricted_egress",
        "HTTP_PROXY",
        "ALL_PROXY",
        "skills/list",
        "skills/get",
        "resources/read",
        "resources/directory/read",
        "prompts/get",
        "zelcage-guide",
        "skill://zelcage-sandbox/SKILL.md",
    ] {
        assert!(
            instructions.contains(needle),
            "instructions missing `{needle}`"
        );
    }
}

async fn verify_tools_and_schemas(client: &reqwest::Client, base: &str) {
    let tools_msg = rpc_call(client, base, 2, "tools/list", json!({})).await;
    let tools = tools_msg["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 9);
    assert!(
        tools.iter().all(|t| t["name"].as_str() != Some("attach")),
        "MCP surface must never expose an `attach` tool"
    );

    let find_tool = |name: &str| -> &Value {
        tools
            .iter()
            .find(|t| t["name"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("missing tool `{name}`"))
    };

    for readonly in ["snapshot", "screenshot"] {
        let props = &find_tool(readonly)["inputSchema"]["properties"];
        assert!(
            props.get("resize").is_none(),
            "{readonly} must remain strictly read-only without a `resize` parameter"
        );
    }

    // No tool description or schema definition across all 9 tools should leak `zelcage-guide`.
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        let serialized = serde_json::to_string(tool).unwrap();
        assert!(
            !serialized.contains("zelcage-guide"),
            "tool `{name}` (description or schema) should not mention `zelcage-guide`"
        );

        let schema = &tool["inputSchema"];
        for shared_prop in ["session_id", "pane_id", "tab_id", "wait"] {
            if schema["properties"].get(shared_prop).is_some() {
                let desc = prop_description(schema, shared_prop);
                assert!(
                    !desc.is_empty() && desc.len() <= 96,
                    "tool `{name}` shared property `{shared_prop}` description length {} out of (0, 96]: {desc:?}",
                    desc.len()
                );
            }
        }
    }

    for ro_name in ["get_topology", "snapshot", "screenshot", "wait_for"] {
        assert_eq!(
            find_tool(ro_name)["annotations"]["readOnlyHint"],
            json!(true),
            "{ro_name} should have readOnlyHint = true"
        );
    }
    for rw_name in [
        "create_session",
        "close_session",
        "send_input",
        "run_command",
        "action",
    ] {
        assert_eq!(
            find_tool(rw_name)["annotations"]["readOnlyHint"],
            json!(false),
            "{rw_name} should have readOnlyHint = false"
        );
    }

    // Tool descriptions stay decoupled from parameter enums and examples.
    let create_desc = find_tool("create_session")["description"].as_str().unwrap();
    assert!(create_desc.contains("network_mode"));
    assert!(create_desc.contains("HTTP_PROXY"));
    assert!(create_desc.contains("ALL_PROXY"));
    let run_desc = find_tool("run_command")["description"].as_str().unwrap();
    assert!(run_desc.contains("restricted_egress"));
    assert!(run_desc.contains("HTTP_PROXY"));

    let action_desc = find_tool("action")["description"].as_str().unwrap();
    for preset in ["grid_2x2", "left_right_stack", "two_col"] {
        assert!(
            !action_desc.contains(preset),
            "action tool description should not enumerate layout preset `{preset}`"
        );
    }
    let send_desc = find_tool("send_input")["description"].as_str().unwrap();
    assert!(!send_desc.contains("Ctrl+c"));

    verify_parameter_schemas(&find_tool);
}

fn verify_parameter_schemas<'a>(find_tool: &impl Fn(&'a str) -> &'a Value) {
    // Unique parameters keep detailed descriptions, enums, defaults, bounds, and examples in the tool schema.
    verify_create_session_schema(&find_tool("create_session")["inputSchema"]);

    let snap_schema = &find_tool("snapshot")["inputSchema"];
    assert!(prop_description(snap_schema, "lines").len() > 80);
    assert!(prop_description(snap_schema, "include_ansi").len() > 80);

    let shot_schema = &find_tool("screenshot")["inputSchema"];
    assert!(prop_description(shot_schema, "theme").len() > 40);
    assert!(prop_description(shot_schema, "format").len() > 60);

    let send_schema = &find_tool("send_input")["inputSchema"];
    assert!(prop_description(send_schema, "keys").len() > 120);
    assert!(prop_description(send_schema, "keys").contains("Ctrl+"));
    let run_schema = &find_tool("run_command")["inputSchema"];
    assert!(prop_description(run_schema, "command").len() > 80);
    assert!(prop_description(run_schema, "capture_exit_code").len() > 80);
    assert_eq!(
        run_schema["properties"]["capture_exit_code"]["default"],
        json!(false)
    );

    let wait_mode_json = serde_json::to_string(&run_schema["$defs"]["WaitMode"]).unwrap();
    for mode in ["none", "fixed_ms", "idle", "regex"] {
        assert!(
            wait_mode_json.contains(mode),
            "WaitMode schema missing variant `{mode}`"
        );
    }
    let wait_cfg = &run_schema["$defs"]["WaitConfig"];
    assert_eq!(
        wait_cfg["properties"]["timeout_ms"]["maximum"],
        json!(120_000)
    );
    assert!(
        wait_cfg["description"].is_string() || prop_description(run_schema, "wait").len() <= 96
    );

    let action_schema = &find_tool("action")["inputSchema"];
    assert!(prop_description(action_schema, "op").len() > 100);
    let op_json = serde_json::to_string(&action_schema["$defs"]["ActionOp"]).unwrap();
    for op_variant in [
        "new_pane",
        "close_pane",
        "new_tab",
        "close_tab",
        "rename_pane",
        "rename_tab",
    ] {
        assert!(
            op_json.contains(op_variant),
            "ActionOp schema missing variant `{op_variant}`"
        );
    }
    let dir_desc = prop_description(action_schema, "direction");
    assert!(dir_desc.len() > 60);
    assert!(dir_desc.contains("side-by-side"));
    assert!(dir_desc.contains("vertical split line"));
    assert!(dir_desc.contains("stacked"));
    assert!(dir_desc.contains("horizontal split line"));
    assert!(!dir_desc.contains("vertical split)"));
    assert!(prop_description(action_schema, "name").len() > 80);
    assert!(prop_description(action_schema, "layout").len() > 80);
    assert!(prop_description(action_schema, "layout").contains("grid_2x2"));
}

fn verify_create_session_schema(create_schema: &Value) {
    assert!(prop_description(create_schema, "workspace").len() > 80);
    assert!(prop_description(create_schema, "sandbox_policy").len() > 60);
    let policy_schema = &create_schema["$defs"]["SandboxPolicy"];
    assert_eq!(
        policy_schema["properties"]["network_enabled"]["default"],
        json!(true)
    );
    assert_eq!(
        policy_schema["properties"]["memory_max_mb"]["maximum"],
        json!(1_048_576)
    );
    assert_eq!(
        policy_schema["properties"]["cpu_quota_percent"]["maximum"],
        json!(102_400)
    );
    assert_eq!(
        policy_schema["properties"]["tasks_max"]["maximum"],
        json!(65_536)
    );
    assert!(policy_schema["properties"]["network_mode"].is_object());
    let net_mode_json = serde_json::to_string(&create_schema["$defs"]["NetworkMode"]).unwrap();
    for needle in [
        "disabled",
        "restricted_egress",
        "host",
        "HTTP_PROXY",
        "ALL_PROXY",
        "socat",
    ] {
        assert!(
            net_mode_json.contains(needle),
            "NetworkMode schema missing `{needle}`"
        );
    }
    let egress_schema = &create_schema["$defs"]["EgressPolicy"];
    for field in [
        "allow_public_internet",
        "allow_loopback_ports",
        "deny_cidrs",
    ] {
        assert!(
            egress_schema["properties"][field].is_object(),
            "EgressPolicy schema missing field `{field}`"
        );
    }
    assert_eq!(
        egress_schema["properties"]["allow_public_internet"]["default"],
        json!(true)
    );
    let enc_desc = prop_description(create_schema, "encoding");
    assert!(enc_desc.len() > 60);
    assert!(enc_desc.contains("utf-8"));
    assert!(enc_desc.contains("gbk"));
}

async fn verify_skills(client: &reqwest::Client, base: &str) {
    let skills_msg = rpc_call(client, base, 3, "skills/list", json!({})).await;
    let skills: Vec<Skill> =
        serde_json::from_value(skills_msg["result"]["skills"].clone()).unwrap();
    validate_skills(&skills).unwrap();
    let skill_names: Vec<&str> = skills.iter().map(Skill::name).collect();
    assert!(skill_names.contains(&"zelcage-sandbox"));
    assert!(skill_names.contains(&"zelcage-troubleshooting"));

    for skill in &skills {
        let SkillResources::Files(files) = &skill.resources else {
            panic!("expected static file manifest for {}", skill.uri);
        };
        assert_ne!(files.len(), 0);
        for file in files {
            let read_msg = rpc_call(
                client,
                base,
                4,
                "resources/read",
                json!({ "uri": file.uri }),
            )
            .await;
            let contents = read_msg["result"]["contents"].as_array().unwrap();
            assert_eq!(contents.len(), 1);
            let text = contents[0]["text"].as_str().unwrap();
            file.verify(text.as_bytes()).unwrap();
        }
    }

    let get_ok = rpc_call(
        client,
        base,
        5,
        "skills/get",
        json!({ "uri": "skill://zelcage-sandbox/SKILL.md" }),
    )
    .await;
    assert_eq!(
        get_ok["result"]["skill"]["frontmatter"]["name"],
        "zelcage-sandbox"
    );

    let get_unknown = rpc_call(
        client,
        base,
        6,
        "skills/get",
        json!({ "uri": "skill://missing/SKILL.md" }),
    )
    .await;
    assert_eq!(get_unknown["error"]["code"], -32602);

    let get_non_skill_md = rpc_call(
        client,
        base,
        7,
        "skills/get",
        json!({ "uri": "skill://zelcage-sandbox/references/parameters.md" }),
    )
    .await;
    assert_eq!(get_non_skill_md["error"]["code"], -32602);
}

async fn verify_resources(client: &reqwest::Client, base: &str) {
    let res_list = rpc_call(client, base, 8, "resources/list", json!({})).await;
    let uris: Vec<&str> = res_list["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["uri"].as_str())
        .collect();
    assert!(uris.contains(&"skill://index.json"));
    assert!(uris.contains(&"skill://zelcage-sandbox/SKILL.md"));
    assert!(uris.contains(&"skill://zelcage-troubleshooting/SKILL.md"));

    let tmpl_list = rpc_call(client, base, 9, "resources/templates/list", json!({})).await;
    assert_eq!(
        tmpl_list["result"]["resourceTemplates"][0]["uriTemplate"],
        "skill://{skill}/{+path}"
    );

    let idx_read = rpc_call(
        client,
        base,
        10,
        "resources/read",
        json!({ "uri": "skill://index.json" }),
    )
    .await;
    assert_eq!(
        idx_read["result"]["contents"][0]["mimeType"],
        "application/json"
    );
    let idx_json: Value =
        serde_json::from_str(idx_read["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(idx_json["version"], env!("CARGO_PKG_VERSION"));

    let missing_res = rpc_call(
        client,
        base,
        11,
        "resources/read",
        json!({ "uri": "skill://zelcage-sandbox/does-not-exist.md" }),
    )
    .await;
    assert!(missing_res["error"].is_object());

    let dir_root = rpc_call(
        client,
        base,
        12,
        "resources/directory/read",
        json!({ "uri": "skill://zelcage-sandbox" }),
    )
    .await;
    let dir_items = dir_root["result"]["resources"].as_array().unwrap();
    assert!(dir_items.iter().any(|r| {
        r["uri"] == "skill://zelcage-sandbox/examples" && r["mimeType"] == "inode/directory"
    }));

    let dir_examples = rpc_call(
        client,
        base,
        13,
        "resources/directory/read",
        json!({ "uri": "skill://zelcage-sandbox/examples/" }),
    )
    .await;
    assert_eq!(
        dir_examples["result"]["resources"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let dir_not_dir = rpc_call(
        client,
        base,
        14,
        "resources/directory/read",
        json!({ "uri": "skill://zelcage-sandbox/SKILL.md" }),
    )
    .await;
    assert_eq!(dir_not_dir["error"]["code"], -32602);
}

async fn verify_prompts(client: &reqwest::Client, base: &str) {
    let prompts_list = rpc_call(client, base, 15, "prompts/list", json!({})).await;
    let prompt_names: Vec<&str> = prompts_list["result"]["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(
        prompt_names,
        vec![
            "zelcage-guide",
            "zelcage-session-workflow",
            "zelcage-debug-pane"
        ]
    );

    for (id, focus, needle) in [
        (16, None, "Human-Observable"),
        (17, Some("parameters"), "WaitConfig"),
        (18, Some("observability"), "nohup server"),
    ] {
        let params = match focus {
            Some(f) => json!({ "name": "zelcage-guide", "arguments": { "focus": f } }),
            None => json!({ "name": "zelcage-guide" }),
        };
        let p = rpc_call(client, base, id, "prompts/get", params).await;
        let text = p["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap();
        assert!(
            text.contains(needle),
            "missing `{needle}` in focus={focus:?}"
        );
    }

    let bad_focus = rpc_call(
        client,
        base,
        19,
        "prompts/get",
        json!({ "name": "zelcage-guide", "arguments": { "focus": "bogus" } }),
    )
    .await;
    assert_eq!(bad_focus["error"]["code"], -32602);

    let wf_ok = rpc_call(
        client,
        base,
        20,
        "prompts/get",
        json!({
            "name": "zelcage-session-workflow",
            "arguments": { "workspace": "demo-app", "task": "Run cargo test" }
        }),
    )
    .await;
    let wf_text = wf_ok["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(wf_text.contains("demo-app"));
    assert!(wf_text.contains("Run cargo test"));

    verify_workflow_and_debug_prompts(client, base).await;
}

async fn verify_workflow_and_debug_prompts(client: &reqwest::Client, base: &str) {
    let wf_omitted_ws = rpc_call(
        client,
        base,
        21,
        "prompts/get",
        json!({ "name": "zelcage-session-workflow", "arguments": { "task": "Inspect build" } }),
    )
    .await;
    assert!(
        wf_omitted_ws["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("auto-created under `~/.zelcage/`")
    );

    let wf_missing_task = rpc_call(
        client,
        base,
        22,
        "prompts/get",
        json!({ "name": "zelcage-session-workflow", "arguments": { "workspace": "demo" } }),
    )
    .await;
    assert_eq!(wf_missing_task["error"]["code"], -32602);

    let dbg_ok = rpc_call(
        client,
        base,
        23,
        "prompts/get",
        json!({
            "name": "zelcage-debug-pane",
            "arguments": { "session_id": "0193a1b2c3d47e8f9a0b1c2d3e4f5a6b", "pane_id": "2" }
        }),
    )
    .await;
    assert!(
        dbg_ok["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("pane_id = 2")
    );

    let unknown_prompt = rpc_call(
        client,
        base,
        24,
        "prompts/get",
        json!({ "name": "no-such-prompt" }),
    )
    .await;
    assert_eq!(unknown_prompt["error"]["code"], -32602);
}
