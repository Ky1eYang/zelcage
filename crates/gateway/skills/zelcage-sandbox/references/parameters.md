# Zelcage Shared Tool Parameters Reference

Tool schemas keep descriptions short for shared parameters to save context tokens. This reference defines every shared parameter across all zelcage MCP tools.

---

## 1. Addressing Parameters (`session_id`, `tab_id`, `pane_id`)

| Parameter | Type | Where Used | Semantics |
| --- | --- | --- | --- |
| `session_id` | `string` (32 lowercase hex chars) | All tools except `create_session` | Unique identifier of a running sandboxed Zellij session (UUID v7 simple hex). Obtained from `create_session` or the Web Dashboard. |
| `pane_id` | `integer` (`u32 >= 0`) | `snapshot`, `screenshot`, `send_input`, `run_command`, `wait_for`, `action` | Numeric Zellij terminal pane identifier (maps to `terminal_<pane_id>` inside Zellij). Obtained from `create_session`, `get_topology`, or `action(op="new_pane")`. |
| `tab_id` | `integer` (`u32 >= 0`, optional in `PaneRef`) | `snapshot`, `screenshot`, `send_input`, `run_command`, `wait_for`, `action` | Stable numeric Zellij tab identifier (never tab visual `position`). Optional hint on pane tools; **required** for `action` when `op` is `close_tab` or `rename_tab`, and optional target tab for `op = "new_pane"`. |

---

## 2. Unified Wait Strategy (`wait` / `WaitConfig`)

Used by `send_input`, `run_command`, and `wait_for`. Every wait returns a `SnapshotData` payload containing `text`, `wait_status`, `elapsed_ms`, `cols`, `rows`, `cursor`, and optional `exit_code`.

All wait modes are strictly bounded by `timeout_ms`.

### Fields of `wait`

| Field | Type | Bounds / Default | Meaning |
| --- | --- | --- | --- |
| `mode` | `"none" \| "fixed_ms" \| "idle" \| "regex"` | Default `"idle"` | Selects completion condition. |
| `idle_ms` | `integer` | `100..=10000`, default `500` | Required quiet window (no new PTY output bytes from the pane) when `mode = "idle"`. |
| `fixed_ms` | `integer \| null` | `0..=30000`, required for `fixed_ms` | Fixed sleep duration in ms before taking the final snapshot (clamped by `timeout_ms`). |
| `regex` | `string \| null` | `1..=1024` bytes, required for `regex` | Rust `regex` pattern matched incrementally against new lines (plus a bounded trailing overlap window). |
| `timeout_ms` | `integer` | `500..=120000`, default `10000` | Hard deadline in milliseconds; returns `wait_status = "timeout"` with latest snapshot if reached. |

### `wait_status` Values Returned

- `"none"`: Returned immediately when `mode = "none"`.
- `"completed"`: `fixed_ms` elapsed cleanly.
- `"idle"`: Pane output stayed quiet for `idle_ms`.
- `"matched"`: `regex` matched pane output.
- `"timeout"`: Hard `timeout_ms` limit expired before condition was met (command/process may still be running in the pane—use `wait_for` or `snapshot` to keep observing).

### Choosing the Right Wait Mode

- **Quick shell commands**: Default (`mode: "idle"`, `idle_ms: 500`) works well.
- **Prompts / servers / REPL readiness**: Use `mode: "regex"` (e.g. `"Listening on :|❯|\\$ $"`), with `timeout_ms` sized for startup (e.g. `15000`–`30000`).
- **Interactive keystrokes in a TUI**: Use `mode: "idle"` with shorter `idle_ms: 150..=300` or `mode: "fixed_ms"` (`fixed_ms: 150`) if UI repaints slowly.
- **Fire-and-check-later**: Use `mode: "none"` for long builds/servers, then poll or await completion later with `wait_for`.

---

## 3. Key Names for `send_input.keys`

Each entry in `keys` (max 256 per call) encodes to raw terminal bytes:

- **Line / Whitespace / Editing**: `Enter` (`Return`, `CR` -> `\r`), `LF` (`Newline` -> `\n`), `Tab` (`\t`), `Shift+Tab` (`Backtab` -> `\x1b[Z`), `Esc` (`Escape` -> `\x1b`), `Backspace` (`BS` -> `\x7f`), `Space` (` `)
- **Navigation**: `Up`, `Down`, `Left`, `Right`, `Home`, `End`, `Insert`, `Delete` (`Del`), `PageUp` (`PgUp`), `PageDown` (`PgDn`)
- **Function Keys**: `F1` through `F12`
- **Modifiers**:
  - `Ctrl+<key>` (also `Ctrl-<key>` or `C-<key>`): letters `a`..`z`, plus `@`, `[`, `\`, `]`, `^`, `_`, `?` (e.g. `Ctrl+c`, `Ctrl+d`, `Ctrl+z`, `Ctrl+l`)
  - `Alt+<key>` (also `Alt-<key>`): prepends ESC (`0x1b`) before `<key>` (recursive, e.g. `Alt+Enter`, `Alt+x`)
- **Single printable character**: any single Unicode scalar character (e.g. `"y"`, `"q"`, `"1"`)
