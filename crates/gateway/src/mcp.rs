//! MCP Server (`rmcp` over Streamable HTTP at `/mcp`).
//!
//! Exposes the 9 v0.1.0 tools from `docs/v0_1/plans/gemini-code-1796369322780.md`.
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
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::schemars::{self, JsonSchema};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio_util::sync::CancellationToken;

use crate::session::{GatewayError, SessionManager};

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
    vec![
        Tool::new(
            "create_session",
            "Create a sandboxed Zellij session and return session_id with initial tab_id/pane_id.",
            schema_for::<CreateSessionInput>(),
        ),
        Tool::new(
            "close_session",
            "Destroy the session's cgroup process tree and clean up its socket directory and registry entry.",
            schema_for::<SessionRef>(),
        ),
        Tool::new(
            "get_topology",
            "List all tabs and terminal panes (ID, title, geometry, focus, exit status) in a session.",
            schema_for::<SessionRef>(),
        ),
        Tool::new(
            "snapshot",
            "Read-only plain-text (or ANSI) pane contents and scrollback without changing viewport or focus.",
            schema_for::<SnapshotInput>(),
        ),
        Tool::new(
            "screenshot",
            "Read-only rasterized PNG/WebP screenshot (Base64) of a pane with optional text preview.",
            schema_for::<ScreenshotInput>(),
        ),
        Tool::new(
            "send_input",
            "Send interactive text or key sequences (without implicit Enter) to a pane without moving human focus.",
            schema_for::<SendInputInput>(),
        ),
        Tool::new(
            "run_command",
            "Execute a shell command in a pane (appends newline) and return a snapshot per wait strategy.",
            schema_for::<RunCommandInput>(),
        ),
        Tool::new(
            "action",
            "Execute low-frequency layout operations (new_pane, close_pane, new_tab, close_tab, rename_pane, rename_tab).",
            schema_for::<ActionInput>(),
        ),
        Tool::new(
            "wait_for",
            "Wait without sending input until a pane becomes idle, matches a regex, or hits timeout_ms.",
            schema_for::<WaitForInput>(),
        ),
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
        GatewayError::BadRequest(m) => McpError::invalid_params(m, None),
        GatewayError::NotFound => McpError::invalid_params("session not found", None),
        GatewayError::PaneNotFound(p) => {
            McpError::invalid_params(format!("pane {p} not found"), None)
        }
        GatewayError::Closing => McpError::invalid_params("session is closing", None),
        GatewayError::Timeout => McpError::internal_error("operation timed out", None),
        GatewayError::Internal(m) => McpError::internal_error(m, None),
    }
}

impl ServerHandler for ZelcageMcp {
    fn get_info(&self) -> ServerConfig {
        let mut cfg = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        cfg.server_info = Implementation::new("zelcage", env!("CARGO_PKG_VERSION"));
        cfg.instructions = Some(
            "Stateless Zellij sandbox orchestration. Call create_session first, then address panes by session_id + pane_id."
                .to_owned(),
        );
        cfg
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
