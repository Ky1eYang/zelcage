---
name: zelcage-troubleshooting
description: Diagnose and recover hung panes, wait timeouts, exited shells, cgroup OOM kills, and network-isolated sandbox failures in zelcage.
version: "0.2.3"
allowed-tools:
  - get_topology
  - snapshot
  - screenshot
  - send_input
  - wait_for
  - action
  - create_session
  - close_session
---

# Zelcage Troubleshooting Playbook

## 1. Common Failure Modes & Diagnoses

| Symptom | Likely Cause | Recommended Fix |
| --- | --- | --- |
| `wait_status: "timeout"` | Long-running build/command exceeded `timeout_ms`, or interactive prompt expects input/confirmation. | Inspect `SnapshotData.text` from the timeout response. Use `wait_for` (`idle` or `regex` with higher `timeout_ms` up to `120000`) to continue waiting, or `send_input` (`Enter` / `Ctrl+c`) if blocked on a prompt. |
| `get_topology` shows `exited: true` | Pane process exited (normal exit or signal). Check `exit_status`. | Read final output via `snapshot(lines=200)` first so evidence is preserved, then open a new named pane (`action` -> `new_pane`) instead of writing to an exited pane. |
| `exit_status: 137` or sudden SIGKILL | cgroup v2 memory ceiling (`sandbox_policy.memory_max_mb`, default 2048 MiB) or host OOM triggered. | Close unneeded processes, or recreate the session with a higher `sandbox_policy.memory_max_mb` / smaller parallelism (e.g. `CARGO_BUILD_JOBS=2`). |
| DNS / socket connection failure inside sandbox | Session may have been created with `sandbox_policy.network_enabled: false` (`--unshare-net`), or host DNS is unreachable. | Check session policy and recreate with `sandbox_policy.network_enabled: true` if external network access is needed. |
| `capture_exit_code` returns `null` or corrupts input | `capture_exit_code: true` was used while a REPL, TUI, pager, or nested shell consumed the injected `; printf ...` line. | Leave `capture_exit_code: false` inside TUIs/REPLs; return to the POSIX shell prompt first. |

## 2. Example Recovery Sequence

See `skill://zelcage-troubleshooting/examples/recover-stuck-pane.md` for a concrete step-by-step recovery workflow.
