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
            "Create an isolated Linux + headless Zellij session backed by a read-write workspace (relative to `~/.zelcage` or auto-created when omitted), returning `session_id`, resolved `workspace`, and the initial `tab_id`/`pane_id`. Pass a descriptive `name` so human co-viewers can identify the session in the Web Dashboard. Full parameter semantics & workflow rules: see the `zelcage-guide` prompt or `skill://zelcage-sandbox/SKILL.md`.",
            schema_for::<CreateSessionInput>(),
        )
        .with_title("Create Sandboxed Zellij Session")
        .with_annotations(rw_non_destructive()),
        Tool::new(
            "close_session",
            "Idempotently destroy a session's cgroup process tree, Zellij server, socket directory, and registry entry. Leave sessions open when human co-viewers still need to inspect terminal output unless teardown is requested.",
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
            "Read-only snapshot of all Zellij tabs and terminal panes (`tab_id`, `pane_id`, `title`, geometry, `is_focused`, `exited`, `exit_status`) in a session. Call this before mutating an existing session so you respect human focus (`is_focused`) and never target exited panes.",
            schema_for::<SessionRef>(),
        )
        .with_title("Get Session Topology")
        .with_annotations(ro()),
        Tool::new(
            "snapshot",
            "Strictly read-only pane text (or ANSI) capture without resizing the viewport or changing focus. Returns current visible screen lines (or up to `lines` trailing scrollback lines) with `cols`, `rows`, and optional `cursor`.",
            schema_for::<SnapshotInput>(),
        )
        .with_title("Read Pane Text Snapshot")
        .with_annotations(ro()),
        Tool::new(
            "screenshot",
            "Strictly read-only rasterized PNG/WebP screenshot (returned as Base64 structured JSON + MCP image block) with optional `text_preview`, without resizing the viewport or moving human focus. Ideal for verifying TUIs, ANSI colors, and visual layout.",
            schema_for::<ScreenshotInput>(),
        )
        .with_title("Capture Pane Screenshot")
        .with_annotations(ro()),
        Tool::new(
            "send_input",
            "Write raw UTF-8 `text` and/or named `keys` directly to a pane by `pane_id` without moving human focus and without appending an implicit newline. Use for interactive TUIs, REPLs, prompts, and control signals (e.g. `Ctrl+c`). Full `wait` and `keys` semantics: see `zelcage-guide` prompt.",
            schema_for::<SendInputInput>(),
        )
        .with_title("Send Raw Input or Keys to Pane")
        .with_annotations(rw_non_destructive()),
        Tool::new(
            "run_command",
            "Execute a shell command visibly in the addressed pane (appends newline) without moving human focus, then wait and return a `SnapshotData`. Keep commands foreground and observable—avoid stealth redirects (`nohup ... >/dev/null 2>&1 &`) or clearing screen (`clear`/`reset`). Leave `capture_exit_code: false` inside TUIs/REPLs. Shared `session_id`/`pane_id`/`wait` details: see `zelcage-guide` prompt.",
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
            "Perform low-frequency Zellij layout operations (`new_pane`, `close_pane`, `new_tab`, `close_tab`, `rename_pane`, `rename_tab`). `new_pane` splits without stealing human focus (`--no-focus`) and locks its `name` stickily; `new_tab` supports `layout` presets (`single`, `two_col`, `left_right_stack`, `grid_2x2`) or raw KDL to build multi-pane tabs in one call. Always set descriptive `name` labels so human co-viewers can follow your work across panes.",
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
            "Passively wait without sending input until a pane becomes `idle`, matches a `regex`, or hits `timeout_ms`, returning a `SnapshotData` with `wait_status` and `elapsed_ms`. Shared `wait` semantics: see `zelcage-guide` prompt.",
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
                "). There is NO attach tool: call `create_session` (or `get_topology`) and address panes directly via `session_id` + `pane_id` without moving human focus. Keep all work transparent and observable to human co-viewers (name sessions/tabs/panes, use `action(op=\"new_tab\", layout=...)` for multi-pane layouts, run commands visibly in foreground panes, avoid silent background redirects or `clear`). Read prompt `zelcage-guide` or skill `skill://zelcage-sandbox/SKILL.md` (`skills/list` + `resources/read`) for shared parameter details (`session_id`, `tab_id`, `pane_id`, `wait`, `keys`) and worked examples."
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
                let res = self.sessions.create_session(input).await.map_err(map_err)?;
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
