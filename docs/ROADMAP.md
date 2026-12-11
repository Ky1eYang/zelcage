# zelcage Roadmap

This document tracks the versioned evolution of **zelcage** — from initial Linux sandbox isolation through MCP ergonomics, restricted egress networking, terminal multi-encoding transcoding, and single-binary packaging — alongside planned future directions.

---

## Shipped Releases

### `v0.2.x` — Network Hardening, Multi-Encoding & Release Readiness

#### `v0.2.3` — Persistent Workspace UX, Rolling `.cast` Ring & `RulerNav` Compliance
- **Configurable `PATH` & `/shared` RW output area**: Added runtime in-memory `GET/PUT /api/settings/environment`, CLI `--default-path` / `--shared-dir` / `--shared-dir-enabled`, MCP ceiling guardrails, and Dashboard Environment Defaults editor.
- **Sandbox `~` bound to session workspace**: Pointed `$HOME` directly to `spec.workspace` while isolating Zellij config/cache and shell hooks in `/run/zelcage-meta`.
- **Workspaces inspector & safe cleanup**: Added bounded directory listing, UTF-8 text preview, streaming file download, and active-session-guarded deletion (`GET/DELETE /api/workspaces`).
- **4-segment rolling `.cast` ring with `vt100` keyframes**: Retains the latest recording window within `max_recording_bytes` in O(1) per event with timestamp rebasing from `0.000`.
- **Left `RulerNav` overhaul**: Aligned `SectionRuler` with `drafting-ui` (`>= 1400px` clear left gutter, `scroll-margin-top`, bottom-of-page clamp, and `scrollend` click lock).

#### `v0.2.2` — Unified Single-Binary Packaging & Open-Source Standards
- **Unified Cargo `build.rs` packaging**: `zelcage-gateway` defaults to the `bundle` feature, compiling and embedding `zellij-bridge-plugin.wasm`, `zelcage-sandbox-init`, and `web/dist` strictly inside `OUT_DIR` (with `ZELCAGE_SKIP_BUNDLE=1` / `--no-default-features` fast-dev escape hatches and `ZELCAGE_PREBUILT_*` overrides). Runtime atomically extracts sandbox assets by SHA-256 into `$XDG_RUNTIME_DIR/zellij-gw/assets/<hash>/` and serves the Dashboard directly from memory.
- **Cargo `crates.io`-ready naming & metadata**: Renamed workspace packages to `zelcage-*` (`zelcage-protocol`, `zelcage-sandbox-runner`, `zelcage-term-render`, `zelcage-zellij-bridge-plugin`, `zelcage-gateway`) and populated full repository, license, keyword, and category metadata.
- **Supply-chain & GitHub community standards**: Added `LICENSE-MIT`, `LICENSE-APACHE`, `THIRD_PARTY_NOTICES.md` (including MPL-2.0 source disclosures for `colored` and `option-ext` via `zellij-tile`), `CHANGELOG.md`, `CONTRIBUTING.md`, `CODE_OF_CONDUCT.md`, `SECURITY.md`, issue/PR templates, and GitHub Actions CI.
- **Documentation consolidation**: Streamlined English `README.md` & `AGENTS.md`, added `docs/README_zh.md`, replaced the `docs/v0_1/` and `docs/v0_2/` archive directories with this `docs/ROADMAP.md`, and updated the web `favicon.svg`.

#### `v0.2.1` — Restricted Egress Zero-Exposure Hardening & Dynamic Network UI
- **Zero-exposure `/etc` & host-IP guardrails**: Isolated `/etc/resolv.conf` and `/etc/hosts` via read-only bind mounts for `restricted_egress` and `disabled` sessions; auto-detected host non-loopback interface IPs and enforced immutable guardrails (`DEFAULT_DENY_CIDRS`, host IPs, and `gateway_listen_port`).
- **Runtime network configuration**: Added in-memory `GET/PUT /api/settings/network` (gateway defaults) and `GET/PATCH /api/sessions/{id}/network` (lock-free `watch` hot-reload of `EgressPolicy` for new outbound connections in `restricted_egress` sessions without severing active sockets).
- **Web Dashboard controls**: Added runtime Network Defaults panel, per-session network badges, and live egress policy editor drawer.

#### `v0.2.0` — MCP Ergonomics, Restricted Egress Proxy & Terminal Encoding Transcoder
- **Three-tier MCP schema decoupling**: Separated shared primitives (`instructions`), tool action/side-effect summaries (`description`), and parameter constraints/ranges/defaults (JSON Schema), making all 9 tools self-contained for legacy MCP clients while preserving SEP-2640 Skills, Resources, and Prompts.
- **Zero-dependency restricted egress (`NetworkMode::RestrictedEgress`)**: Combined `bwrap --unshare-net` with an in-process Rust HTTP/SOCKS5 proxy over Unix domain sockets, single-resolution DNS binding (anti-rebinding), loopback port ceilings, and comprehensive RFC reserved/private CIDR blocking.
- **Built-in multi-encoding PTY transcoder**: Added `encoding_rs`-based bidirectional UTF-8 ↔ legacy encoding (`gbk`, `gb18030`, `shift_jis`, `euc-jp`, `euc-kr`, `big5`, `windows-1252`, etc.) shim (`zc-enc` / `zc-shell`) with `OSC 7770` hot-switching and zero-overhead UTF-8 passthrough.

---

### `v0.1.x` — Core Sandbox, Co-Viewing Terminal & Recording Foundation

#### `v0.1.5` — Drafting UI Alignment, Replay Timeline & Default Networking
- Aligned Web UI with crisp light/dark drafting typography (`Inter` + `JetBrains Mono`) and added client-side offline `.cast` (v2/v3) upload & replay.
- Added non-blocking `SOCK_DGRAM` (`cmd.sock`) shell hook command capture + 4 KiB MCP operation markers for the collapsible Replay `Operations` timeline.
- Switched default session network behavior to enabled (opt-out via `--unshare-net`) and formalized PATCH/MINOR version governance.

#### `v0.1.4` — Native Asciicast v2 Recording & GIF Export
- Added outer-PTY native asciicast v2 (`.cast`) recording on `AnchorClient` with bounded buffers, resize jitter filtering, and per-file byte caps.
- Integrated `asciinema-player` v3 fixed max-canvas playback and streaming `agg` GIF export (with optional shrink-clear and Nerd Font configuration).

#### `v0.1.3` — Blueprint Ivory Theme & Skills over MCP
- Introduced Blueprint Ivory dual-theme Dashboard and `⌘K` command palette.
- Implemented SEP-2640 Skills over MCP (`skills/list`, `skills/get`), MCP Resources (`skill://...`), and MCP Prompts (`zelcage-guide`, `zelcage-session-workflow`, `zelcage-debug-pane`).

#### `v0.1.0` — Initial Architecture & End-to-End Platform
- Established strict control-plane (`zelcage-gateway`) vs. execution-plane (sandboxed headless Zellij server) separation: `1 Session = 1 Zellij Server = 1 Socket Dir = 1 systemd scope`.
- Delivered Linux isolation (`systemd-run --user --scope` cgroup v2 + `bwrap` + Landlock LSM), focus-free `zellij-bridge-plugin` (`wasm32-wasip1`), pure-Rust `term-render` (PNG/WebP + text preview), bounded Wait engine (`none` / `fixed_ms` / `idle` / `regex`), SQLite keyset-paginated registry, Bearer/OAuth2 JWT auth, and React 19 + `xterm.js` co-viewing terminal.

---

## Planned Directions

### `v0.2.x` (Near-Term)
- **`crates.io` publication**: Publish `zelcage-*` crates with automated prebuilt asset workflows or `cargo-binstall` / GitHub Release artifacts.
- **Automated release pipelines**: Multi-arch Linux release binaries (`x86_64`, `aarch64`) with SHA-256 checksums and SBOM / license attestation.

### `v0.3.x` (Mid-Term)
- **Optional L3/L4 egress isolation**: Evaluate an optional unprivileged userspace network stack (`TUN` + `smoltcp`) for CLI tools that ignore `HTTP_PROXY` / `ALL_PROXY` environment variables.
- **Session templates & audit logs**: Reusable declarative sandbox/layout presets and structured exportable audit trails for multi-agent workflows.
- **Human-in-the-loop approval hooks**: Optional policy-gated approval workflows for sensitive commands or egress destinations.
