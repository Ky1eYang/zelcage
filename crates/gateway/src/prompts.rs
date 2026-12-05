//! MCP Prompts providing detailed shared-parameter documentation,
//! Zellij human-observability rules, and workflow templates.

use rmcp::ErrorData as McpError;
use rmcp::model::{
    GetPromptRequestParams, GetPromptResult, JsonObject, ListPromptsResult, Prompt, PromptArgument,
    PromptMessage, Role,
};

use crate::skills::{
    SKILL_EXAMPLE_MULTI_PANE_MD, SKILL_EXAMPLE_RECOVER_MD, SKILL_EXAMPLE_TUI_MD,
    SKILL_OBSERVABILITY_MD, SKILL_PARAMETERS_MD, SKILL_SANDBOX_MD,
};

/// Returns all prompts exposed by `zelcage`.
pub fn list_prompts() -> ListPromptsResult {
    ListPromptsResult::with_all_items(vec![
        Prompt::new(
            "zelcage-guide",
            Some(
                "Complete zelcage operating guide: detailed shared parameter semantics (session_id, tab_id, pane_id, wait, keys), Zellij human-observability rules, and worked examples.",
            ),
            Some(vec![
                PromptArgument::new("focus")
                    .with_title("Guide Section")
                    .with_description(
                        "Optional section filter: `all` (default), `parameters`, `observability`, or `examples`.",
                    )
                    .with_required(false),
            ]),
        )
        .with_title("Zelcage Operating Guide & Parameter Reference"),
        Prompt::new(
            "zelcage-session-workflow",
            Some(
                "Generate a transparent, human-observable sandbox execution plan using named Zellij panes and foreground commands.",
            ),
            Some(vec![
                PromptArgument::new("workspace")
                    .with_title("Workspace Path")
                    .with_description(
                        "Optional workspace subdir relative to `~/.zelcage` (auto-created if missing), or omit to auto-generate a per-session dir.",
                    )
                    .with_required(false),
                PromptArgument::new("task")
                    .with_title("Task Description")
                    .with_description("What you want the agent to accomplish inside the sandbox.")
                    .with_required(true),
                PromptArgument::new("network_enabled")
                    .with_title("Enable Network")
                    .with_description("Optional `true` or `false` (default `false`).")
                    .with_required(false),
            ]),
        )
        .with_title("Start Transparent Sandbox Workflow"),
        Prompt::new(
            "zelcage-debug-pane",
            Some(
                "Step-by-step diagnostic checklist for recovering a stalled, timed-out, or exited Zellij pane without erasing scrollback.",
            ),
            Some(vec![
                PromptArgument::new("session_id")
                    .with_title("Session ID")
                    .with_description("Target 32-char hex session_id.")
                    .with_required(true),
                PromptArgument::new("pane_id")
                    .with_title("Pane ID")
                    .with_description("Optional numeric pane_id to inspect first.")
                    .with_required(false),
            ]),
        )
        .with_title("Diagnose & Recover Sandbox Pane"),
    ])
}

/// Renders one prompt by name and validates its arguments.
pub fn get_prompt(params: GetPromptRequestParams) -> Result<GetPromptResult, McpError> {
    let args = params.arguments.unwrap_or_default();
    match params.name.as_str() {
        "zelcage-guide" => build_guide_prompt(&args),
        "zelcage-session-workflow" => build_workflow_prompt(&args),
        "zelcage-debug-pane" => build_debug_prompt(&args),
        other => Err(McpError::invalid_params(
            format!("unknown prompt `{other}`"),
            None,
        )),
    }
}

fn optional_str<'a>(args: &'a JsonObject, key: &str) -> Result<Option<&'a str>, McpError> {
    match args.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then_some(trimmed))
        }
        Some(_) => Err(McpError::invalid_params(
            format!("prompt argument `{key}` must be a string"),
            None,
        )),
    }
}

fn required_str<'a>(args: &'a JsonObject, key: &str) -> Result<&'a str, McpError> {
    optional_str(args, key)?.ok_or_else(|| {
        McpError::invalid_params(format!("missing required prompt argument `{key}`"), None)
    })
}

fn build_guide_prompt(args: &JsonObject) -> Result<GetPromptResult, McpError> {
    let focus = optional_str(args, "focus")?.unwrap_or("all");
    let body = match focus {
        "all" => format!(
            "{SKILL_SANDBOX_MD}\n---\n\n{SKILL_PARAMETERS_MD}\n---\n\n{SKILL_OBSERVABILITY_MD}\n---\n\n{SKILL_EXAMPLE_MULTI_PANE_MD}\n---\n\n{SKILL_EXAMPLE_TUI_MD}"
        ),
        "parameters" => SKILL_PARAMETERS_MD.to_owned(),
        "observability" => format!("{SKILL_SANDBOX_MD}\n---\n\n{SKILL_OBSERVABILITY_MD}"),
        "examples" => format!(
            "{SKILL_EXAMPLE_MULTI_PANE_MD}\n---\n\n{SKILL_EXAMPLE_TUI_MD}\n---\n\n{SKILL_EXAMPLE_RECOVER_MD}"
        ),
        other => {
            return Err(McpError::invalid_params(
                format!(
                    "invalid `focus` value `{other}`; expected one of: all, parameters, observability, examples"
                ),
                None,
            ));
        }
    };

    Ok(
        GetPromptResult::new(vec![PromptMessage::new_text(Role::User, body)])
            .with_description(format!("zelcage operating guide (section: {focus})")),
    )
}

fn build_workflow_prompt(args: &JsonObject) -> Result<GetPromptResult, McpError> {
    let workspace_line = optional_str(args, "workspace")?.map_or_else(
        || "(auto-created under `~/.zelcage/`)".to_owned(),
        |w| format!("`{w}` (resolved under `~/.zelcage/` if relative)"),
    );
    let task = required_str(args, "task")?;
    let net_str = optional_str(args, "network_enabled")?.unwrap_or("false");
    let network_enabled = match net_str {
        "true" => true,
        "false" => false,
        other => {
            return Err(McpError::invalid_params(
                format!("invalid `network_enabled` value `{other}`; expected `true` or `false`"),
                None,
            ));
        }
    };

    let text = format!(
        "Run the following task inside a sandboxed Zellij session via zelcage MCP tools, keeping every action visible and easy for human co-viewers to inspect in the Web Dashboard:\n\n\
         - **Workspace**: {workspace_line}\n\
         - **Network Enabled**: `{network_enabled}`\n\
         - **Task**: {task}\n\n\
         Follow these mandatory rules:\n\
         1. Call `create_session` with a descriptive `name` reflecting this task and `sandbox_policy.network_enabled = {network_enabled}`.\n\
         2. Label panes/tabs clearly using `action` (`rename_pane`, `rename_tab`, `new_pane` with `name`). Put long-running processes (servers/watchers) in their own foreground pane instead of hiding them with `nohup ... >/dev/null 2>&1 &`.\n\
         3. Run commands visibly with `run_command`; never clear screen (`clear`/`reset`) or discard output to `/dev/null` to hide traces.\n\
         4. Only set `capture_exit_code: true` when the pane is at an interactive POSIX shell prompt (never inside TUIs/REPLs).\n\
         5. Check focus (`is_focused`) via `get_topology` before touching shared panes; verify key visual output with `snapshot` or `screenshot`, and leave the session/panes intact unless cleanup is requested.\n\n\
         Reference `skill://zelcage-sandbox/references/parameters.md` (or the `zelcage-guide` prompt) if you need full semantics for `session_id`, `tab_id`, `pane_id`, `wait`, or `keys`."
    );

    Ok(
        GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
            .with_description("Transparent, human-observable zelcage session workflow"),
    )
}

fn build_debug_prompt(args: &JsonObject) -> Result<GetPromptResult, McpError> {
    let session_id = required_str(args, "session_id")?;
    let pane_hint = optional_str(args, "pane_id")?.map_or_else(
        || "Inspect all panes from `get_topology` first.".to_owned(),
        |p| format!("Start with `pane_id = {p}` after checking topology."),
    );

    let text = format!(
        "Diagnose the pane state in zelcage session `{session_id}` without erasing scrollback or disturbing human focus:\n\n\
         {pane_hint}\n\n\
         1. Call `get_topology` for `{session_id}` to inspect `tabs`, `panes`, `is_focused`, `exited`, and `exit_status`.\n\
         2. Call `snapshot(lines=200)` (and `screenshot` if a TUI may be rendered) on any stalled or exited pane to capture full evidence before sending input.\n\
         3. If `exited == true`, keep the exited pane readable (or report `exit_status`, noting `137` suggests cgroup memory OOM) and open a fresh named pane with `action(op=\"new_pane\")` instead of writing to the dead pane.\n\
         4. If `exited == false` and a command is hung, send `send_input(keys=[\"Ctrl+c\"], wait={{\"mode\":\"idle\"}})` cleanly and confirm recovery.\n\n\
         Full playbook: `skill://zelcage-troubleshooting/SKILL.md`."
    );

    Ok(
        GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
            .with_description("Zelcage pane diagnostic and recovery checklist"),
    )
}
