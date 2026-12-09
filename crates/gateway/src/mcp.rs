//! MCP Server (`rmcp` over Streamable HTTP at `/mcp`).
//!
//! Exposes the 9 tools plus SEP-2640 Skills (`io.modelcontextprotocol/skills`),
//! MCP Resources (`skill://...`), and MCP Prompts (`zelcage-guide`,
//! `zelcage-session-workflow`, `zelcage-debug-pane`).
//! There is intentionally NO `attach` tool: every tool addresses a session
//! statelessly by `session_id`.

use std::sync::{Arc, OnceLock};

use protocol::tools::{
    ActionInput, CreateSessionInput, RunCommandInput, ScreenshotInput, SendInputInput, SessionRef,
    SnapshotInput, WaitForInput,
};
use rmcp::ErrorData as McpError;
use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, GetPromptRequestParams,
    GetPromptResponse, GetSkillRequestParams, GetSkillResult, Implementation, JsonObject,
    ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult, ListSkillsResult,
    ListToolsResult, PaginatedRequestParams, ReadResourceDirectoryRequestParams,
    ReadResourceDirectoryResult, ReadResourceRequestParams, ReadResourceResponse,
    ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
};
use rmcp::schemars::{self, JsonSchema};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio_util::sync::CancellationToken;

use crate::prompts;
use crate::session::{GatewayError, SessionManager};
use crate::skills::EmbeddedSkillCatalog;

#[derive(Debug, Clone)]
pub struct ZelcageMcp {
    sessions: Arc<SessionManager>,
}

impl ZelcageMcp {
    pub fn new(sessions: Arc<SessionManager>) -> Self {
        Self { sessions }
    }
}

pub fn make_streamable_http_service(
    sessions: Arc<SessionManager>,
    cancellation_token: CancellationToken,
) -> StreamableHttpService<ZelcageMcp, LocalSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_cancellation_token(cancellation_token)
        .disable_allowed_hosts();
    StreamableHttpService::new(
        move || Ok(ZelcageMcp::new(Arc::clone(&sessions))),
        Arc::new(LocalSessionManager::default()),
        config,
    )
}

static TOOLS_CACHE: OnceLock<Vec<Tool>> = OnceLock::new();

fn schema_for<T: JsonSchema>() -> Arc<JsonObject> {
    let schema = schemars::schema_for!(T);
    let val = serde_json::to_value(schema).unwrap_or_default();
    let obj = val.as_object().cloned().unwrap_or_default();
    Arc::new(obj)
}

fn tool_defs() -> Vec<Tool> {
    let ro = || {
        ToolAnnotations::new()
            .read_only(true)
            .destructive(false)
            .idempotent(true)
            .open_world(false)
    };
    let rw_non_destructive = || {
        ToolAnnotations::new()
            .read_only(false)
            .destructive(false)
            .idempotent(false)
            .open_world(false)
    };

    vec![
        Tool::new(
            "create_session",
            "Create an isolated Linux + headless Zellij session and return `{ session_id, tab_id, pane_id, workspace, network_mode, topology }`. `network_mode` reports the session's active network isolation level (governed by gateway runtime policy; see `sandbox_policy.network_mode` and `NetworkMode` for `host` / `restricted_egress` / `disabled` differences). In `restricted_egress`, direct sockets and DNS are isolated and tools ignoring proxy env vars must bridge through preconfigured `HTTP_PROXY` / `ALL_PROXY` (e.g. via `socat`). Extended examples and workflows are also published via MCP Skills/Resources (legacy `tools/list`-only clients can rely on server instructions and parameter schemas directly).",
            schema_for::<CreateSessionInput>(),
        )
        .with_title("Create Sandboxed Zellij Session")
        .with_annotations(rw_non_destructive()),
        Tool::new(
            "close_session",
            "Idempotently destroy a session's cgroup process tree, Zellij server, socket directory, and registry entry, returning `{ session_id, closed }`. Leave sessions open when human co-viewers still need to inspect output unless teardown is requested.",
            schema_for::<SessionRef>(),
        )
        .with_title("Close Sandbox Session")
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(true)
                .open_world(false),
        ),
        Tool::new(
            "get_topology",
            "Read-only snapshot of all tabs and terminal panes (`is_focused`, `exited`, geometry, titles) in a session. Call before mutating an existing session so you respect human focus and avoid exited panes.",
            schema_for::<SessionRef>(),
        )
        .with_title("Get Session Topology")
        .with_annotations(ro()),
        Tool::new(
            "snapshot",
            "Strictly read-only pane text (or raw ANSI) capture without resizing the viewport or moving human focus. Returns visible viewport lines (or trailing scrollback) with grid dimensions and optional cursor.",
            schema_for::<SnapshotInput>(),
        )
        .with_title("Read Pane Text Snapshot")
        .with_annotations(ro()),
        Tool::new(
            "screenshot",
            "Strictly read-only rasterized pane screenshot (Base64 structured JSON + MCP image block) with optional plain-text preview, without resizing the viewport or moving human focus.",
            schema_for::<ScreenshotInput>(),
        )
        .with_title("Capture Pane Screenshot")
        .with_annotations(ro()),
        Tool::new(
            "send_input",
            "Write raw text and/or control keys directly to the addressed pane without moving human focus and without appending an implicit newline, then wait and return `SnapshotData`.",
            schema_for::<SendInputInput>(),
        )
        .with_title("Send Raw Input or Keys to Pane")
        .with_annotations(rw_non_destructive()),
        Tool::new(
            "run_command",
            "Execute a shell command visibly in the addressed pane (appends newline) without moving human focus, then wait and return `SnapshotData`. Keep commands foreground and observable—avoid stealth redirects or clearing the screen. In `restricted_egress` sessions, direct external sockets and DNS are blocked: route non-proxy-aware tools through preconfigured `HTTP_PROXY` / `ALL_PROXY` (e.g. `socat`).",
            schema_for::<RunCommandInput>(),
        )
        .with_title("Run Command Visibly in Pane")
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(false)
                .open_world(true),
        ),
        Tool::new(
            "action",
            "Perform low-frequency Zellij pane and tab layout mutations and return `{ session_id, op, ok, tab_id, pane_id }`. `new_pane` splits without stealing human focus (`--no-focus`), while `new_tab` returns `tab_id` only (call `get_topology` to inspect newly created pane IDs); always assign descriptive names.",
            schema_for::<ActionInput>(),
        )
        .with_title("Manage Zellij Panes and Tabs")
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(false)
                .open_world(false),
        ),
        Tool::new(
            "wait_for",
            "Passively wait without sending input until the addressed pane meets its wait condition or hits the timeout ceiling, returning `SnapshotData` with `wait_status` and `elapsed_ms`.",
            schema_for::<WaitForInput>(),
        )
        .with_title("Wait for Pane Idle or Regex")
        .with_annotations(ro()),
    ]
}

fn parse_args<T: DeserializeOwned>(args: Option<JsonObject>) -> Result<T, McpError> {
    let val = serde_json::Value::Object(args.unwrap_or_default());
    serde_json::from_value(val).map_err(|e| McpError::invalid_params(e.to_string(), None))
}

fn json_ok<T: Serialize>(value: &T) -> Result<CallToolResponse, McpError> {
    let val =
        serde_json::to_value(value).map_err(|e| McpError::internal_error(e.to_string(), None))?;
    Ok(CallToolResult::structured(val).into())
}

fn map_err(e: GatewayError) -> McpError {
    match e {
        GatewayError::BadRequest(m) | GatewayError::Conflict(m) => {
            McpError::invalid_params(m, None)
        }
        GatewayError::NotFound => McpError::invalid_params("session not found", None),
        GatewayError::PaneNotFound(p) => {
            McpError::invalid_params(format!("pane {p} not found"), None)
        }
        GatewayError::Closing => McpError::invalid_params("session is closing", None),
        GatewayError::NotImplemented(m) | GatewayError::Internal(m) => {
            McpError::internal_error(m, None)
        }
        GatewayError::Timeout => McpError::internal_error("operation timed out", None),
    }
}

impl ServerHandler for ZelcageMcp {
    fn get_info(&self) -> ServerConfig {
        let mut cfg = ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .enable_resources()
                .enable_skills_with_directory_read()
                .build(),
        );
        cfg.server_info = Implementation::new("zelcage", env!("CARGO_PKG_VERSION"));
        cfg.instructions = Some(
            concat!(
                "Stateless Zellij sandbox orchestration (v",
                env!("CARGO_PKG_VERSION"),
                "; 1 session = 1 headless Zellij server). There is NO attach tool: address panes statelessly via `session_id` + `pane_id`; pane writes/reads/splits never steal human focus. Keep work observable in foreground panes (name sessions/tabs/panes; avoid stealth background redirects or clearing the screen).\n",
                "Shared parameters: `session_id` (32-char lowercase hex from `create_session`), `tab_id` & `pane_id` (stable numeric IDs from `create_session`/`get_topology`/`action`), and `wait` (post-action wait supporting `none`, `fixed_ms`, `idle` [default], or `regex`, bounded by `timeout_ms <= 120000`).\n",
                "Network modes: sessions run in `host` (full host netns), `restricted_egress` (isolated netns + sanitized `/etc/hosts` & empty `/etc/resolv.conf` + host-managed proxy blocking LAN/host/IMDS CIDRs and DNS rebinding), or `disabled` (offline). `create_session` returns the effective `network_mode` (subject to the gateway's active runtime ceiling). Inside `restricted_egress`, proxy-unaware TCP tools (`telnet`, `ssh`, raw clients) cannot dial out directly and must bridge via preconfigured `HTTP_PROXY` or `ALL_PROXY` (e.g. `socat TCP-LISTEN:<port>,bind=127.0.0.1,reuseaddr PROXY:127.0.0.1:<host>:<port>,proxyport=${HTTP_PROXY##*:}`).\n",
                "Output contract: wait-capable tools return `SnapshotData` (`{ session_id, tab_id, pane_id, cols, rows, cursor, text, wait_status, elapsed_ms, exit_code }`) where `wait_status` is `none | completed | idle | matched | timeout`; timeouts return `SnapshotData` with `wait_status = \"timeout\"` rather than an RPC error.\n",
                "Capabilities: supports SEP-2640 Skills (`skills/list`, `skills/get`), MCP Resources (`resources/read`, `resources/directory/read` for `skill://zelcage-sandbox/SKILL.md` and `skill://zelcage-troubleshooting/SKILL.md`), and MCP Prompts (`prompts/get` for `zelcage-guide`, `zelcage-session-workflow`, `zelcage-debug-pane`). Legacy MCP clients that only support `tools/list` and `tools/call` can rely directly on these instructions and each tool's parameter schema."
            )
            .to_owned(),
        );
        cfg
    }

    fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListPromptsResult, McpError>> + Send + '_ {
        std::future::ready(Ok(prompts::list_prompts()))
    }

    fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<GetPromptResponse, McpError>> + Send + '_ {
        std::future::ready(prompts::get_prompt(request).map(Into::into))
    }

    fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListResourcesResult, McpError>> + Send + '_ {
        std::future::ready(Ok(EmbeddedSkillCatalog::global().list_resources()))
    }

    fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListResourceTemplatesResult, McpError>> + Send + '_
    {
        std::future::ready(Ok(EmbeddedSkillCatalog::global().list_resource_templates()))
    }

    fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ReadResourceResponse, McpError>> + Send + '_ {
        std::future::ready(
            EmbeddedSkillCatalog::global()
                .read_resource(&request.uri)
                .map(Into::into),
        )
    }

    fn list_skills(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListSkillsResult, McpError>> + Send + '_ {
        std::future::ready(Ok(EmbeddedSkillCatalog::global().list_skills()))
    }

    fn get_skill(
        &self,
        request: GetSkillRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<GetSkillResult, McpError>> + Send + '_ {
        std::future::ready(EmbeddedSkillCatalog::global().get_skill(&request.uri))
    }

    fn read_resource_directory(
        &self,
        request: ReadResourceDirectoryRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ReadResourceDirectoryResult, McpError>> + Send + '_
    {
        std::future::ready(EmbeddedSkillCatalog::global().read_resource_directory(&request.uri))
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListToolsResult, McpError>> + Send + '_ {
        let tools = TOOLS_CACHE.get_or_init(tool_defs).clone();
        std::future::ready(Ok(ListToolsResult {
            tools,
            ..ListToolsResult::default()
        }))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let args = request.arguments;
        match request.name.as_ref() {
            "create_session" => {
                let input: CreateSessionInput = parse_args(args)?;
                let res = self
                    .sessions
                    .create_session_mcp(input)
                    .await
                    .map_err(map_err)?;
                json_ok(&res)
            }
            "close_session" => {
                let input: SessionRef = parse_args(args)?;
                let res = self
                    .sessions
                    .close_session(&input.session_id)
                    .await
                    .map_err(map_err)?;
                json_ok(&res)
            }
            "get_topology" => {
                let input: SessionRef = parse_args(args)?;
                let res = self
                    .sessions
                    .get_topology(&input.session_id)
                    .await
                    .map_err(map_err)?;
                json_ok(&res)
            }
            "snapshot" => {
                let input: SnapshotInput = parse_args(args)?;
                let res = self.sessions.snapshot(input).await.map_err(map_err)?;
                json_ok(&res)
            }
            "screenshot" => {
                let input: ScreenshotInput = parse_args(args)?;
                let res = self.sessions.screenshot(input).await.map_err(map_err)?;
                let val = serde_json::to_value(&res)
                    .map_err(|e| McpError::internal_error(e.to_string(), None))?;
                let mut result = CallToolResult::structured(val);
                result.content.push(ContentBlock::image(
                    res.data_base64.clone(),
                    res.mime_type.clone(),
                ));
                Ok(result.into())
            }
            "send_input" => {
                let input: SendInputInput = parse_args(args)?;
                let res = self.sessions.send_input(input).await.map_err(map_err)?;
                json_ok(&res)
            }
            "run_command" => {
                let input: RunCommandInput = parse_args(args)?;
                let res = self.sessions.run_command(input).await.map_err(map_err)?;
                json_ok(&res)
            }
            "action" => {
                let input: ActionInput = parse_args(args)?;
                let res = self.sessions.action(input).await.map_err(map_err)?;
                json_ok(&res)
            }
            "wait_for" => {
                let input: WaitForInput = parse_args(args)?;
                let res = self.sessions.wait_for(input).await.map_err(map_err)?;
                json_ok(&res)
            }
            other => Err(McpError::method_not_found::<
                rmcp::model::CallToolRequestMethod,
            >())
            .map_err(|mut err| {
                err.message = format!("unknown tool `{other}`").into();
                err
            }),
        }
    }
}
