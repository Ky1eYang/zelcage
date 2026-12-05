# Zellij Conventions & Human-Observability Guide

Because zelcage runs a real persistent Zellij server streamed live to the Web Dashboard (`/session/:session_id`), humans can watch every tab, pane, and command in real time. Treat every action as pair-programming on a shared monitor.

---

## 1. Anti-Patterns vs Recommended Practices

| Behavior | Why It Fails Observability | Do This Instead |
| --- | --- | --- |
| Running `nohup server >/dev/null 2>&1 &` inside a shell pane | Process runs invisibly; no live logs in any pane; human sees an idle prompt and cannot tell a daemon is running or failing. | Create a dedicated pane (`action` -> `new_pane`, `name: "dev-server"`, `direction: "right"`) and run the server in the foreground inside that pane. |
| Calling `clear`, `reset`, or hiding errors in subshells `(cmd) >/dev/null` | Erases audit trail and diagnostic context from the shared viewport and scrollback. | Keep standard output/stderr visible in the pane; if output is noisy, run targeted checks or add a separate pane (`name: "logs"`). |
| Working inside unnamed `Pane #1` for everything | Interleaves server logs, build errors, and shell prompts; confusing for human reviewers. | Rename the initial pane (`action` -> `rename_pane`, e.g. `"workspace"`), split clean panes (`"build"`, `"tests"`, `"server"`), or organize tasks into named tabs (`new_tab`, `rename_tab`). |
| Running destructive commands blindly or writing into the human's focused pane | Interrupts human typing or clobbers their current screen context. | Call `get_topology` first. Inspect `is_focused`; pick or create your own agent pane rather than writing into a pane the human is actively using. |
| Destroying a session immediately after an error or test run | Prevents human inspection of terminal scrollback and final pane state. | Leave the session and panes intact with clear output when handing back to the user; only call `close_session` when explicitly ending the session or cleaning up disposable test runs. |

---

## 2. Focus-Free Zellij Rules

1. **Always address by numeric `pane_id`** (never assume pane `0` or `1` across restarts; read `pane_id` from `create_session`, `action`, or `get_topology`).
2. **Respect `--no-focus`**: `action(op="new_pane")` passes `--no-focus` under the hood so splitting a pane does not yank the Web UI focus away from the human.
3. **Never resize the session on read**: `snapshot` and `screenshot` read the anchor client's exact dimensions (`cols` x `rows`) without modifying them. If you need wider output, configure `initial_cols`/`initial_rows` at `create_session` time instead of guessing.
4. **Use `screenshot` when layout or formatting matters**: `snapshot` returns clean text, while `screenshot` lets both you and humans verify TUI borders, ANSI status colors, diffs, progress bars, and visual rendering exactly as displayed in Zellij.
