#!/usr/bin/env bash
# Pre-flight check for Linux sandbox acceptance environment (docs/v0_1/acceptance.md).
set -euo pipefail

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

ok() {
  echo "OK:   $*"
}

[[ "$(uname -s)" == "Linux" ]] || fail "Linux is required"
ok "OS $(uname -r)"

# Cgroup v2 controllers
cg_file="/sys/fs/cgroup/cgroup.controllers"
[[ -r "$cg_file" ]] || fail "cgroup v2 ($cg_file) not found"
cg_ctrls="$(cat "$cg_file")"
for req in cpu memory pids; do
  grep -qw "$req" <<<"$cg_ctrls" || fail "cgroup v2 controller '$req' missing ($cg_ctrls)"
done
ok "cgroup v2 controllers: $cg_ctrls"

# Landlock
if [[ -r /sys/kernel/security/lsm ]] && grep -qw landlock /sys/kernel/security/lsm; then
  ok "Landlock LSM enabled"
else
  echo "WARN: Landlock not listed in /sys/kernel/security/lsm (best-effort may degrade)"
fi

# Unprivileged user namespaces
command -v unshare >/dev/null || fail "unshare not found"
unshare -Ur true || fail "unprivileged user namespaces unavailable (unshare -Ur true failed)"
ok "unprivileged user namespaces enabled"

# bwrap
command -v bwrap >/dev/null || fail "bwrap not found"
ok "$(bwrap --version)"

# systemd-run --user
command -v systemd-run >/dev/null || fail "systemd-run not found"
systemctl --user is-system-running >/dev/null 2>&1 || systemctl --user status >/dev/null 2>&1 || true
systemd-run --user --scope --quiet -- true || fail "systemd-run --user --scope failed"
ok "systemd-run --user --scope works"

# zellij >= 0.46
command -v zellij >/dev/null || fail "zellij not found in PATH"
zver="$(zellij --version | awk '{print $2}')"
ok "zellij $zver"
IFS='.' read -r zmaj zmin _ <<<"$zver"
if (( zmaj == 0 && zmin < 46 )); then
  fail "zellij >= 0.46 required, found $zver"
fi

# XDG_RUNTIME_DIR
[[ -n "${XDG_RUNTIME_DIR:-}" && -d "$XDG_RUNTIME_DIR" && -w "$XDG_RUNTIME_DIR" ]] \
  || fail "XDG_RUNTIME_DIR must be set to a writable directory"
ok "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR"

# Optional: agg (for GIF export from .cast recordings) & Nerd Font
if command -v agg >/dev/null 2>&1; then
  ok "$(agg --version 2>&1 | head -n1)"
else
  echo "WARN: agg not found in PATH (optional; Web .cast replay still works, install agg to enable GIF export)"
fi
if command -v fc-list >/dev/null 2>&1; then
  if fc-list : family 2>/dev/null | grep -qiE "nerd font|nf"; then
    ok "Nerd Font detected (Zellij status-bar glyphs preserved in agg GIFs)"
  else
    echo "WARN: no Nerd Font detected by fc-list (optional; install JetBrainsMono/FiraCode Nerd Font for crisp Zellij icons in GIFs)"
  fi
fi
