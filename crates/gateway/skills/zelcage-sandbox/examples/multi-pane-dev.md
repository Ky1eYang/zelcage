# Example: Multi-Pane Development & Verification Workflow

This walkthrough shows how to organize a visible multi-pane Zellij workspace (main shell + background server pane + test pane) without stealing human focus or hiding background work.

## Step 1: Create a Named Sandbox Session

```json
{
  "tool": "create_session",
  "arguments": {
    "name": "webapp-dev",
    "workspace": "webapp-dev",
    "initial_cols": 140,
    "initial_rows": 44,
    "sandbox_policy": {
      "memory_max_mb": 2048,
      "cpu_quota_percent": 200,
      "tasks_max": 256,
      "network_enabled": false
    }
  }
}
```

Passing a relative `"workspace": "webapp-dev"` automatically creates and resolves `~/.zelcage/webapp-dev`. You can also omit `"workspace"` to auto-create a traceable per-session folder under `~/.zelcage/`. Assume `create_session` returns `session_id = "0193..."`, initial `tab_id = 0`, `pane_id = 0`.

## Step 2: Label the Initial Pane & Open Dedicated Named Panes

Label pane `0` as `"shell"`, open a right split for `"server"`, and open a bottom split for `"tests"`:

```json
{
  "tool": "action",
  "arguments": {
    "session_id": "0193...",
    "op": "rename_pane",
    "pane_id": 0,
    "name": "shell"
  }
}
```

```json
{
  "tool": "action",
  "arguments": {
    "session_id": "0193...",
    "op": "new_pane",
    "tab_id": 0,
    "direction": "right",
    "name": "server"
  }
}
```

Suppose `new_pane` returns `pane_id = 1`. Split one more pane `"tests"`:

```json
{
  "tool": "action",
  "arguments": {
    "session_id": "0193...",
    "op": "new_pane",
    "tab_id": 0,
    "direction": "down",
    "name": "tests"
  }
}
```

Suppose this returns `pane_id = 2`.

## Step 3: Start the Server Visibly in Pane 1 (Foreground + Regex Wait)

Do **not** background it with `& >/dev/null`. Run it in the foreground of pane `1` and wait until its readiness banner appears:

```json
{
  "tool": "run_command",
  "arguments": {
    "session_id": "0193...",
    "pane_id": 1,
    "command": "python3 -m http.server 8080 --bind 127.0.0.1",
    "capture_exit_code": false,
    "wait": {
      "mode": "regex",
      "regex": "Serving HTTP on",
      "timeout_ms": 10000
    }
  }
}
```

## Step 4: Run Smoke Checks in Pane 2 (With Exit Code Capture)

Because pane `2` is at a clean POSIX shell prompt, `capture_exit_code: true` is safe:

```json
{
  "tool": "run_command",
  "arguments": {
    "session_id": "0193...",
    "pane_id": 2,
    "command": "curl -fsS http://127.0.0.1:8080/ >/dev/null && echo OK",
    "capture_exit_code": true,
    "wait": {
      "mode": "idle",
      "idle_ms": 500,
      "timeout_ms": 10000
    }
  }
}
```

## Step 5: Inspect Server Logs & Capture a Visual Screenshot

Check pane `1` to verify the HTTP 200 access log appeared visibly for the human co-viewer:

```json
{
  "tool": "screenshot",
  "arguments": {
    "session_id": "0193...",
    "pane_id": 1,
    "theme": "dark",
    "format": "png",
    "include_text_preview": true
  }
}
```

When handing off to the user, keep the session alive so they can inspect both panes in the Web Dashboard, or call `close_session` only when teardown is requested.
