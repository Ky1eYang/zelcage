# zelcage

**Sandboxed Linux terminal orchestration for human–AI co-viewing over Web & MCP** (`v0.2.2`)

[English](README.md) | [简体中文](docs/README_zh.md) · [Roadmap](docs/ROADMAP.md) · [Changelog](CHANGELOG.md) · [Third-Party Notices](THIRD_PARTY_NOTICES.md)

---

## Overview

`zelcage` strictly separates the **control plane** (`zelcage-gateway`, on the host) from the **execution plane** (headless Zellij servers inside Linux sandboxes). Every session maps `1:1` to an isolated Zellij server, socket directory, and `systemd` scope—letting AI agents (via MCP Streamable HTTP) and human operators (via the browser terminal) collaborate in the same live workspace without stealing focus or resizing each other's viewport.

### Key Capabilities

- **Layered Linux Sandbox**: `systemd-run --user --scope` (cgroup v2 memory/CPU/PIDs limits with `OOMPolicy=continue`), `bubblewrap` (mount/PID/IPC/UTS/cgroup namespaces hiding `~/.ssh`, `~/.aws`, etc.), and irreversible **Landlock LSM** rules.
- **Controlled Network Isolation**: Supports `host`, `disabled` (`--unshare-net`), and zero-dependency `restricted_egress` (built-in Unix-socket HTTP/SOCKS5 proxy with anti-DNS-rebinding, private/host-IP CIDR guardrails, isolated `/etc/hosts` & `/etc/resolv.conf`, and live policy hot-reload).
- **Focus-Free WASM Control**: `zellij-bridge-plugin` (`wasm32-wasip1`) runs headless inside each session and performs topology discovery, pane-addressed writes, and read-only scrollback capture over `zellij pipe` without moving human cursor focus.
- **Pure-Rust Terminal Rendering & Wait Engine**: `zelcage-term-render` rasterizes ANSI grids directly into PNG/WebP + text previews without a browser; the unified Wait engine (`none`, `fixed_ms`, `idle`, `regex`) is bounded by `timeout_ms <= 120000`.
- **Native Asciicast Replay & GIF Export**: Records outer-PTY sessions as standard **asciicast v2** (`.cast`) with bounded buffers, resize jitter filtering, and command/MCP operation markers; plays back in-browser via `asciinema-player` v3 and exports GIFs via optional `agg`.
- **Multi-Encoding PTY Transcoder**: Built-in `encoding_rs` bidirectional shim (`zc-enc` / `zc-shell`) supporting legacy encodings (`gbk`, `gb18030`, `shift_jis`, `euc-jp`, `big5`, etc.) with `OSC 7770` hot-switching and zero-overhead UTF-8 passthrough.
- **Single-Binary Distribution**: `cargo build --release -p zelcage-gateway` compiles and embeds the WASM plugin, `zelcage-sandbox-init`, and `web/dist` into one self-contained binary.

---

## Quick Start

### Prerequisites

- **OS**: Linux with unprivileged user namespaces, cgroup v2 (`cpu`, `memory`, `pids`), `systemd --user`, Landlock LSM, and writable `XDG_RUNTIME_DIR`.
- **Runtime tools** (on `PATH`): `bubblewrap` (`bwrap`), `systemd-run`, `zellij` (`>= 0.46`), and optional `agg` for GIF export.
- **Build tools**: Rust stable (Edition 2024, `wasm32-wasip1` target, `clippy`, `rustfmt` — see [rust-toolchain.toml](rust-toolchain.toml)) and Node.js + `pnpm` (for bundled Web UI).

Verify host capabilities first:

```bash
bash scripts/preflight.sh
```

### Install & Run

```bash
# Install via Cargo (crates.io) — installs `zelcage` and `zelcage-sandbox-init`
cargo install zelcage

# Or install prebuilt Linux binaries via cargo-binstall
cargo binstall zelcage

# Start with auto-generated Bearer token (printed in startup banner)
zelcage
```

Or build from source:

```bash
# Build bundled `zelcage` + `zelcage-sandbox-init` via build.rs
cargo build --release -p zelcage
./target/release/zelcage
```

Open `http://127.0.0.1:7681` for the Web Dashboard, or connect your MCP client to `http://127.0.0.1:7681/mcp`.

#### Development & Fast Iteration

```bash
# Fast Rust-only check/test without rebuilding WASM/web
ZELCAGE_SKIP_BUNDLE=1 cargo clippy --workspace --all-targets -- -D warnings
ZELCAGE_SKIP_BUNDLE=1 cargo test --workspace

# WASM plugin lint
cargo clippy -p zelcage-zellij-bridge-plugin --target wasm32-wasip1 -- -D warnings

# Frontend dev server with HMR (proxies /api, /mcp, /ws to gateway)
ZELCAGE_SKIP_BUNDLE=1 cargo run -p zelcage -- --no-token
cd web && pnpm dev
```

Prebuilt artifacts can also be injected into `build.rs` for offline/CI builds via `ZELCAGE_PREBUILT_WASM` and `ZELCAGE_PREBUILT_WEB_DIR`. Pass `--no-default-features` to compile `zelcage` without embedded assets.

---

## Configuration

| Flag | Environment Variable | Default | Description |
| --- | --- | --- | --- |
| `--listen` | `ZELCAGE_LISTEN` | `127.0.0.1:7681` | Bind address (keep on loopback unless fronted by TLS) |
| `--token` | `ZELCAGE_TOKEN` | Random 32-char hex | Bearer token for API / WS / MCP (`>= 16` bytes if explicit) |
| `--no-token` | `ZELCAGE_NO_TOKEN` | `false` | Disable Bearer auth (trusted loopback only) |
| `--workspace-root` | `ZELCAGE_WORKSPACE_ROOT` | `$HOME/.zelcage` | Base directory for relative / auto-created session workspaces |
| `--allowed-root` | — | `[workspace-root]` | Additional allowed workspace roots (repeatable) |
| `--default-network-mode` | `ZELCAGE_DEFAULT_NETWORK_MODE` | `host` | Default sandbox network mode (`host`, `restricted_egress`, `disabled`) |
| `--egress-allow-public-internet` | `ZELCAGE_EGRESS_ALLOW_PUBLIC_INTERNET` | `true` | Allow public internet in `restricted_egress` sessions |
| `--egress-allow-loopback-port` | `ZELCAGE_EGRESS_ALLOW_LOOPBACK_PORT` | none | Allowed host loopback ports in `restricted_egress` (ceiling) |
| `--egress-deny-cidr` | `ZELCAGE_EGRESS_DENY_CIDR` | none | Extra denied CIDRs in `restricted_egress` (repeatable/comma-separated) |
| `--default-encoding` | `ZELCAGE_DEFAULT_ENCODING` | `utf-8` | Default terminal character encoding for new sessions |
| `--recordings-dir` | `ZELCAGE_RECORDINGS_DIR` | `<workspace-root>/recordings` | Persistent `.cast` recording directory |
| `--max-recording-bytes` | `ZELCAGE_MAX_RECORDING_BYTES` | `104857600` (100 MiB) | Per-session `.cast` hard byte limit |
| `--agg-bin` | `ZELCAGE_AGG_BIN` | Auto-detect `PATH` | Optional `agg` binary path for GIF export |
| `--cors-origin` | `ZELCAGE_CORS_ORIGIN` | `*` | Allowed CORS origins (`none` to disable) |
| `--plugin-wasm` / `--init-bin` / `--web-dir` | `ZELCAGE_{PLUGIN_WASM,INIT_BIN,WEB_DIR}` | Embedded bundle | Override bundled runtime assets with external host paths |
| `--oauth2-*` | `ZELCAGE_OAUTH2_*` | Disabled | Optional OAuth2 JWT validation for `/mcp` (with RFC 9728 metadata) |

---

## MCP & HTTP API

`/mcp` implements **MCP Streamable HTTP** with **SEP-2640 Skills over MCP** (`skill://index.json`, `skill://zelcage-sandbox/SKILL.md`, `skill://zelcage-troubleshooting/SKILL.md`), **Resources**, and **Prompts** (`zelcage-guide`, `zelcage-session-workflow`, `zelcage-debug-pane`). All 9 tools address sessions statelessly by `session_id` (no `attach` tool):

- **Lifecycle**: `create_session`, `close_session`
- **Read-Only Observation**: `get_topology`, `snapshot`, `screenshot`
- **Interaction & Wait**: `send_input`, `run_command` (default `capture_exit_code: false`), `wait_for`
- **Layout Management**: `action` (`new_pane`, `close_pane`, `new_tab` with layout presets or KDL, `close_tab`, `rename_pane`, `rename_tab`)

### HTTP / WebSocket Endpoints

- `GET /healthz`, `GET /api/info`, `GET /.well-known/oauth-protected-resource`
- `GET/POST /api/sessions`, `GET/DELETE /api/sessions/{id}`
- `GET/PUT /api/settings/network`, `GET/PATCH /api/sessions/{id}/network`
- `GET /api/recordings`, `GET/DELETE /api/recordings/{id}`, `GET /api/recordings/{id}/cast`, `POST /api/recordings/{id}/gif`
- `GET /ws/session/{id}` (Bearer header or `Sec-WebSocket-Protocol: zelcage.v1, bearer.<token>`)
- `GET/POST /mcp`

---

## Workspace Layout

| Path | Role |
| --- | --- |
| `crates/protocol` (`zelcage-protocol`) | Shared DTOs, newtype IDs, and JSON Schemas (no IO / no async) |
| `crates/sandbox-runner` (`zelcage-sandbox-runner`) | Cgroup v2 + `bwrap` + Landlock runner, egress proxy, PTY transcoder, `zelcage-sandbox-init` |
| `crates/zellij-bridge-plugin` (`zelcage-zellij-bridge-plugin`) | Headless `wasm32-wasip1` Zellij bridge plugin |
| `crates/term-render` (`zelcage-term-render`) | Pure-Rust ANSI grid → PNG/WebP + text preview renderer |
| `crates/gateway` (`zelcage`) | `axum` control plane, `build.rs` bundler, SQLite registry, `rmcp` `/mcp`, WS PTY bridge, Wait engine |
| `web/` | React 19 + TypeScript + Tailwind CSS v4 + `@xterm/xterm` Dashboard, terminal, and replay UI |

---

## Contributing & License

- See [CONTRIBUTING.md](CONTRIBUTING.md), [AGENTS.md](AGENTS.md), and [SECURITY.md](SECURITY.md) for engineering standards and vulnerability reporting.
- Dual-licensed under **MIT** ([LICENSE-MIT](LICENSE-MIT)) or **Apache-2.0** ([LICENSE-APACHE](LICENSE-APACHE)). See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for upstream license disclosures (including MPL-2.0 crates embedded in `zellij-bridge-plugin.wasm`).
