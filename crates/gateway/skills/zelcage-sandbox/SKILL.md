---
name: zelcage-sandbox
description: Operate sandboxed Zellij terminal sessions via zelcage MCP tools with focus-free targeting, structured waits, and human-observable workflows.
version: "0.2.3"
allowed-tools:
  - create_session
  - close_session
  - get_topology
  - snapshot
  - screenshot
  - send_input
  - run_command
  - action
  - wait_for
---

# Zelcage Sandboxed Zellij Orchestration

Zelcage lets you run commands, interact with TUIs/REPLs, and inspect terminal output inside an isolated Linux sandbox (`bwrap` + Landlock + cgroup v2) backed by a headless Zellij server. Humans can watch the exact same session live in the Web Dashboard (`xterm.js`) while you work.

## 1. Core Operating Principles

1. **Stateless Addressing (No `attach`)**: Every tool targets a session via `session_id` (and panes via `pane_id`). There is intentionally no `attach` tool and no hidden active-pane state.
2. **Focus-Free & Read-Only Safety**:
   - `send_input` and `run_command` write directly to the addressed `pane_id` inside Zellij without moving the human co-viewer's focus.
   - `action(op="new_pane")` spawns panes with `--no-focus` so human cursor focus is preserved.
   - `snapshot` and `screenshot` are strictly read-only: they never resize the viewport or change focus.
3. **Always Discover Before Acting**: Call `get_topology` before mutating an existing session so you know every `tab_id`, `pane_id`, `title`, `is_focused`, and whether a pane has `exited`.

## 2. Human-Observable & Transparent Work Rules (Mandatory)

Your Zellij panes are a **shared glass box** for human co-viewers, not a private scratchpad. Follow these rules on every task:

- **Name everything descriptively**:
  - Give `create_session` a meaningful `name` (e.g. `"api-refactor"`, `"rust-build"`).
  - Immediately label initial or newly created panes and tabs via `action` (`new_pane` with `name`, `rename_pane`, `rename_tab`, e.g. `"dev-server"`, `"tests"`, `"logs"`, `"build"`).
- **Keep execution visible in foreground panes**:
  - Run build, test, and diagnostic commands visibly via `run_command` so both input and live output remain readable in pane history.
  - **NEVER** hide work using silent/traceless patterns such as `nohup cmd >/dev/null 2>&1 &`, disowned background subshells with redirected output, wiping output via `clear` / `reset` / `tput clear`, or chaining destructive commands (`rm -rf ... && clear`) without leaving visible output.
- **Separate long-running processes from interactive shells**:
  - Put servers, watchers, or tailers in their own named pane (`op = "new_pane"`, `name = "server"`), and run short commands in a separate pane (`name = "shell"` or `"tests"`).
- **Respect human focus & leave inspection trail**:
  - Check `is_focused` in `get_topology`; if a human is focused on a pane, avoid writing to that pane unless specifically asked.
  - Do **not** immediately `close_pane` or `close_session` right after finishing if a human may want to inspect the terminal state or logs, unless the task explicitly asks for cleanup.

## 3. Zellij & Sandbox Operational Conventions

- **Stable IDs (`tab_id` vs `position`)**: Always use `tab_id` and `pane_id` from `get_topology` or `create_session`/`action` results. Never guess pane/tab IDs from visual position.
- **`capture_exit_code` discipline**: `run_command.capture_exit_code` defaults to `false`. Only set it to `true` when the target pane is sitting at a normal POSIX shell prompt (`bash`, `sh`, `zsh`). Never enable it while the pane runs a TUI, REPL (`python`, `node`), pager (`less`), or SSH/nested prompt—it injects shell syntax (`; printf ... $?`).
- **`run_command` vs `send_input`**:
  - Use `run_command` for shell command lines (it appends a newline automatically).
  - Use `send_input` for interactive programs, partial input, or keystrokes (`keys: ["Ctrl+c"]`, `["Up", "Enter"]`, etc.)—it never appends an implicit newline.
- **Sandbox defaults & network modes**:
  - `create_session` returns `network_mode` (`host`, `restricted_egress`, or `disabled`). Gateway runtime settings govern the default and ceiling: MCP callers inherit the active policy when `network_mode` is omitted and cannot request a looser mode.
  - In `restricted_egress` mode, LAN/host IPs and cloud IMDS are blocked, `/etc/resolv.conf` is blanked, and outbound connections go through preconfigured `HTTP_PROXY`/`HTTPS_PROXY` (HTTP CONNECT) and `ALL_PROXY` (`socks5h://...`). Tools that ignore proxy env vars (e.g. `telnet`, `ssh`, raw TCP tools) must tunnel through the local proxy port (e.g. `socat TCP-LISTEN:2323,bind=127.0.0.1,reuseaddr PROXY:127.0.0.1:<host>:<port>,proxyport="${HTTP_PROXY##*:}" & telnet 127.0.0.1 2323`). Set `sandbox_policy.network_mode: "disabled"` (or legacy `network_enabled: false`) when strict offline isolation is required.
  - Prefer relative workspace subdirectories in `create_session` (e.g. `"workspace": "my-app"` or omit `workspace` completely to auto-create `<name>-<id8>` under `~/.zelcage/`). Only `workspace` persists on the host (excluding `~/.ssh`, `~/.aws`, etc.); cgroup memory/CPU/PIDs are bounded by `sandbox_policy`.

## 4. Progressive Disclosure References & Examples

Read these companion files via `resources/read` as needed:

- **Shared Parameters Reference**: `skill://zelcage-sandbox/references/parameters.md` — full specification of `session_id`, `tab_id`, `pane_id`, `wait` (`WaitConfig`), `WaitMode`, `WaitStatus`, and `send_input.keys`.
- **Zellij Observability Guide**: `skill://zelcage-sandbox/references/zellij-observability.md` — pane layout etiquette and visible-vs-stealth anti-patterns.
- **Multi-Pane Dev Example**: `skill://zelcage-sandbox/examples/multi-pane-dev.md` — start a named server pane, run tests in a split pane, verify visually via `screenshot`.
- **Interactive TUI/REPL Example**: `skill://zelcage-sandbox/examples/interactive-tui.md` — drive a REPL/TUI with `send_input` and read-only `snapshot`/`screenshot`.
