#!/usr/bin/env bash
set -euo pipefail

if [[ "${EUID}" -ne 0 ]]; then
  echo "error: this script must be run as root (e.g. sudo bash $0)" >&2
  exit 1
fi

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd -- "${SCRIPT_DIR}/.." && pwd)"

GATEWAY_BIN="${REPO_DIR}/target/release/zelcage-gateway"
INIT_BIN="${REPO_DIR}/target/release/zelcage-sandbox-init"
WASM_FILE="${REPO_DIR}/target/wasm32-wasip1/release-wasm/zellij-bridge-plugin.wasm"
WEB_DIST_DIR="${REPO_DIR}/web/dist"
HOST_ZELLIJ_BIN="${HOST_ZELLIJ_BIN:-/home/kyle/.local/bin/zellij}"

for path in "${GATEWAY_BIN}" "${INIT_BIN}" "${WASM_FILE}" "${HOST_ZELLIJ_BIN}"; do
  if [[ ! -f "${path}" ]]; then
    echo "error: required artifact not found: ${path}" >&2
    exit 1
  fi
done
if [[ ! -d "${WEB_DIST_DIR}" ]]; then
  echo "error: required frontend dist directory not found: ${WEB_DIST_DIR}" >&2
  exit 1
fi

# 1. Create `sandbox` user with default workspace `/home/sandbox` if missing.
if ! id sandbox >/dev/null 2>&1; then
  useradd -m -d /home/sandbox -s /bin/bash sandbox
  passwd -l sandbox >/dev/null
fi
mkdir -p /home/sandbox/.local/share/zelcage /home/sandbox/.config/systemd/user
chown -R sandbox:sandbox /home/sandbox

# 2. Install release artifacts into `/opt/zelcage` so `sandbox` never needs access to `/home/kyle`.
install -d -m 0755 /opt/zelcage/bin /opt/zelcage/plugins
install -m 0755 "${GATEWAY_BIN}" /opt/zelcage/bin/zelcage-gateway
install -m 0755 "${INIT_BIN}" /opt/zelcage/bin/zelcage-sandbox-init
install -m 0755 "${HOST_ZELLIJ_BIN}" /opt/zelcage/bin/zellij
install -m 0644 "${WASM_FILE}" /opt/zelcage/plugins/zellij-bridge-plugin.wasm
rm -rf /opt/zelcage/web
mkdir -p /opt/zelcage/web
cp -a "${WEB_DIST_DIR}/." /opt/zelcage/web/
chown -R root:root /opt/zelcage
chmod -R a+rX /opt/zelcage

# 3. Stop kyle's existing transient user service (if running) so port 7681 is freed cleanly.
if id kyle >/dev/null 2>&1; then
  KYLE_UID="$(id -u kyle)"
  if [[ -S "/run/user/${KYLE_UID}/bus" ]]; then
    runuser -u kyle -- env \
      XDG_RUNTIME_DIR="/run/user/${KYLE_UID}" \
      DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/${KYLE_UID}/bus" \
      systemctl --user stop zelcage-gateway.service >/dev/null 2>&1 || true
    runuser -u kyle -- env \
      XDG_RUNTIME_DIR="/run/user/${KYLE_UID}" \
      DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/${KYLE_UID}/bus" \
      systemctl --user reset-failed zelcage-gateway.service >/dev/null 2>&1 || true
  fi
fi

# 4. Enable lingering user systemd manager for `sandbox` and wait for its D-Bus socket.
SANDBOX_UID="$(id -u sandbox)"
loginctl enable-linger sandbox
systemctl start "user@${SANDBOX_UID}.service"

BUS_PATH="/run/user/${SANDBOX_UID}/bus"
for _ in $(seq 1 50); do
  if [[ -S "${BUS_PATH}" ]]; then
    break
  fi
  sleep 0.2
done
if [[ ! -S "${BUS_PATH}" ]]; then
  echo "error: timed out waiting for ${BUS_PATH}" >&2
  exit 1
fi

# 5. Install persistent user service under `/home/sandbox/.config/systemd/user/zelcage-gateway.service`.
UNIT_PATH="/home/sandbox/.config/systemd/user/zelcage-gateway.service"
cat > "${UNIT_PATH}" <<'EOF'
[Unit]
Description=zelcage Gateway Server (sandbox user)
After=network-online.target

[Service]
Type=simple
WorkingDirectory=/home/sandbox
Environment="PATH=/opt/zelcage/bin:/usr/local/bin:/usr/bin:/bin"
ExecStart=/opt/zelcage/bin/zelcage-gateway --listen 0.0.0.0:7681 --no-token --workspace-root /home/sandbox --db-path /home/sandbox/.local/share/zelcage/gateway.db --web-dir /opt/zelcage/web --plugin-wasm /opt/zelcage/plugins/zellij-bridge-plugin.wasm --init-bin /opt/zelcage/bin/zelcage-sandbox-init
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
EOF
chown sandbox:sandbox "${UNIT_PATH}"
chmod 0644 "${UNIT_PATH}"

runuser -u sandbox -- env \
  XDG_RUNTIME_DIR="/run/user/${SANDBOX_UID}" \
  DBUS_SESSION_BUS_ADDRESS="unix:path=${BUS_PATH}" \
  systemctl --user daemon-reload
runuser -u sandbox -- env \
  XDG_RUNTIME_DIR="/run/user/${SANDBOX_UID}" \
  DBUS_SESSION_BUS_ADDRESS="unix:path=${BUS_PATH}" \
  systemctl --user enable zelcage-gateway.service
runuser -u sandbox -- env \
  XDG_RUNTIME_DIR="/run/user/${SANDBOX_UID}" \
  DBUS_SESSION_BUS_ADDRESS="unix:path=${BUS_PATH}" \
  systemctl --user restart zelcage-gateway.service

# 6. Verify live `/api/info` reports v0.2.1.
INFO_JSON=""
for _ in $(seq 1 25); do
  if INFO_JSON="$(curl -fsS http://127.0.0.1:7681/api/info 2>/dev/null)"; then
    if [[ "${INFO_JSON}" == *'"version":"0.2.1"'* ]]; then
      echo "Deployed zelcage v0.2.1 under user 'sandbox': ${INFO_JSON}"
      exit 0
    fi
  fi
  sleep 0.2
done

echo "error: zelcage-gateway did not report version 0.2.1 after restart (last response: ${INFO_JSON})" >&2
runuser -u sandbox -- env \
  XDG_RUNTIME_DIR="/run/user/${SANDBOX_UID}" \
  DBUS_SESSION_BUS_ADDRESS="unix:path=${BUS_PATH}" \
  systemctl --user status zelcage-gateway.service --no-pager >&2 || true
exit 1
