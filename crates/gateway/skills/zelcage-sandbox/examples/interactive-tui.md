# Example: Driving an Interactive REPL / TUI Without Losing Focus

Interactive programs (Python/Node REPLs, `less`, `htop`, `vim`, interactive CLI wizards) do not return to a shell prompt after each input. Never pass `capture_exit_code: true` inside a TUI or REPL; use `send_input` instead.

## Step 1: Open & Name an Interactive Pane

```json
{
  "tool": "action",
  "arguments": {
    "session_id": "0193...",
    "op": "new_pane",
    "direction": "right",
    "name": "python-repl"
  }
}
```

Suppose `pane_id = 3`.

## Step 2: Launch the REPL and Wait for Its Prompt (`regex`)

```json
{
  "tool": "run_command",
  "arguments": {
    "session_id": "0193...",
    "pane_id": 3,
    "command": "python3 -q",
    "capture_exit_code": false,
    "wait": {
      "mode": "regex",
      "regex": ">>> ",
      "timeout_ms": 5000
    }
  }
}
```

## Step 3: Send Interactive Expressions with `send_input`

Send `text` plus `keys: ["Enter"]`:

```json
{
  "tool": "send_input",
  "arguments": {
    "session_id": "0193...",
    "pane_id": 3,
    "text": "sum(i * i for i in range(10))",
    "keys": ["Enter"],
    "wait": {
      "mode": "regex",
      "regex": ">>> ",
      "timeout_ms": 5000
    }
  }
}
```

## Step 4: Navigate History or Interrupt / Exit Cleanly

Recall previous command with `Up` + `Enter`, or interrupt with `Ctrl+c`, or exit REPL with `Ctrl+d`:

```json
{
  "tool": "send_input",
  "arguments": {
    "session_id": "0193...",
    "pane_id": 3,
    "keys": ["Ctrl+d"],
    "wait": {
      "mode": "idle",
      "idle_ms": 300,
      "timeout_ms": 5000
    }
  }
}
```

## Step 5: Verify Scrollback or Visual TUI State

```json
{
  "tool": "snapshot",
  "arguments": {
    "session_id": "0193...",
    "pane_id": 3,
    "lines": 80,
    "include_ansi": false
  }
}
```
