# Example: Recovering a Hung or Unresponsive Pane

Follow these steps transparently without clearing pane history so humans can still see what stalled:

## 1. Check Session Topology

```json
{
  "tool": "get_topology",
  "arguments": {
    "session_id": "0193..."
  }
}
```

Confirm the pane still exists and `exited` is `false`.

## 2. Inspect Recent Output & Visual Screen

```json
{
  "tool": "snapshot",
  "arguments": {
    "session_id": "0193...",
    "pane_id": 1,
    "lines": 200,
    "include_ansi": false
  }
}
```

If an interactive full-screen TUI might be waiting on a dialog, also call `screenshot` with `include_text_preview: true`.

## 3. Interrupt Cleanly (`Ctrl+c`) and Wait for Shell Prompt

```json
{
  "tool": "send_input",
  "arguments": {
    "session_id": "0193...",
    "pane_id": 1,
    "keys": ["Ctrl+c"],
    "wait": {
      "mode": "idle",
      "idle_ms": 500,
      "timeout_ms": 5000
    }
  }
}
```

If the process traps `SIGINT`, inspect the snapshot or try `keys: ["q"]` (pagers like `less`) or `keys: ["Ctrl+c", "Ctrl+c"]` before opening a fresh pane with `action(op="new_pane")`.
