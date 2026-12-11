# Changelog

All notable changes to **zelcage** are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.3] - 2026-12-12

### Added
- **Configurable sandbox `PATH` & shared RW output directory**: Added CLI flags (`--default-path`, `--shared-dir`, `--shared-dir-enabled`), runtime in-memory `GET/PUT /api/settings/environment`, per-session `SandboxPolicy` overrides (with MCP ceiling enforcement), safe parent-prefix RO mounting for versioned toolchains (`nvm`/`pyenv`/`conda`), and Dashboard **Environment Defaults** panel.
- **Workspaces lifecycle & file inspector**: Added `GET /api/workspaces`, `GET /api/workspaces/{name}/tree`, `GET /api/workspaces/{name}/file` (UTF-8 preview up to 256 KiB), `GET /api/workspaces/{name}/download` (zero-buffering stream), and `DELETE /api/workspaces/{name}` (409 guard for active sessions), plus Dashboard **Workspaces** table and inspector dialog.
- **Sliding-window `.cast` ring recorder**: Partitioned `max_recording_bytes` into 4 rolling segments with O(1) oldest-segment unlink, `vt100` keyframe restoration at segment boundaries, and timestamp rebasing from `0.000` so long sessions always retain the latest replay window.
- **GitHub Actions Trusted Publishing (OIDC)**: Added `publish-crates` job to `.github/workflows/release.yml` using `rust-lang/crates-io-auth-action@v1`.

### Changed
- **Sandbox `~` (`$HOME`) bound to session workspace**: `$HOME` inside each sandbox now points directly to `spec.workspace`; Zellij config/cache/permissions and shell hooks are isolated under `/run/zelcage-meta` (`XDG_CONFIG_HOME` / `XDG_CACHE_HOME` / `ZDOTDIR` / `ZELCAGE_BASHRC`) so zero dotfiles clutter the workspace.
- **`drafting-ui` `RulerNav` compliance**: Kept left vertical ruler (`data-side="left"`) clear of `max-w-6xl` (`>= 1400px` with non-overlapping absolute hover labels), added `scroll-margin-top`, `rAF` scroll-spy, bottom-of-page clamp, and `scrollend` click-to-jump lock covering `00 Overview` through `04 Recordings`.

## [0.2.2] - 2026-12-09

### Added
- **Unified `crates/gateway/build.rs` bundling (`bundle` feature, default-on)**: Single-command `cargo build --release -p zelcage-gateway` and `cargo install --path crates/gateway` compile and embed `zellij-bridge-plugin.wasm`, `zelcage-sandbox-init`, and `web/dist` strictly inside `OUT_DIR`. Includes `ZELCAGE_SKIP_BUNDLE=1` / `--no-default-features` fast-dev escape hatches and `ZELCAGE_PREBUILT_{WASM,INIT,WEB_DIR}` overrides.
- **Runtime embedded asset loader**: Atomically extracts `zellij-bridge-plugin.wasm` and `zelcage-sandbox-init` by SHA-256 content hash into `$XDG_RUNTIME_DIR/zellij-gw/assets/<hash>/` and serves the Web Dashboard directly from memory with SPA fallback.
- **Open-source compliance & GitHub community standards**: Added `LICENSE-MIT`, `LICENSE-APACHE`, `THIRD_PARTY_NOTICES.md` (including MPL-2.0 source disclosures for `colored` and `option-ext` via `zellij-tile`), `CONTRIBUTING.md`, `CODE_OF_CONDUCT.md`, `SECURITY.md`, issue/PR templates, and GitHub Actions CI.
- **Bilingual documentation & consolidated roadmap**: Rewrote `README.md` and `AGENTS.md` in English, added `docs/README_zh.md`, and consolidated historical version folders into `docs/ROADMAP.md`.

### Changed
- Renamed workspace Cargo packages to `zelcage-*` (`zelcage-protocol`, `zelcage-sandbox-runner`, `zelcage-term-render`, `zelcage-zellij-bridge-plugin`, `zelcage-gateway`) and populated `crates.io`-ready workspace metadata while keeping Rust library crate names unchanged.
- Replaced the default frontend `web/public/favicon.svg` with the custom `zelcage` SVG icon.

## [0.2.1] - 2026-12-09

### Added
- Isolated `/etc/resolv.conf` and `/etc/hosts` bind mounts for `restricted_egress` and `disabled` sessions.
- Automatic host non-loopback interface IP detection injected into immutable egress guardrails alongside `DEFAULT_DENY_CIDRS` and `gateway_listen_port`.
- Runtime network configuration endpoints: `GET/PUT /api/settings/network` (in-memory gateway defaults) and `GET/PATCH /api/sessions/{id}/network` (lock-free `watch` hot-reload of `EgressPolicy` for new outbound connections).
- Web Dashboard Network Defaults panel, session network badges, and live egress policy editor.

## [0.2.0] - 2026-12-08

### Added
- **Three-tier MCP schema ergonomics**: Decoupled shared primitives (`instructions`), tool summaries (`description`), and parameter schemas so all 9 tools work cleanly with both legacy and modern SEP-2640 MCP clients.
- **`NetworkMode::RestrictedEgress`**: Zero-dependency `bwrap --unshare-net` + host Unix-socket HTTP/SOCKS5 proxy with single-resolution DNS anti-rebinding, private CIDR blocking, and loopback port ceilings.
- **Built-in PTY multi-encoding transcoder**: `encoding_rs`-based bidirectional shim (`zc-enc` / `zc-shell`) with `OSC 7770` hot-switching and zero-overhead UTF-8 passthrough.

## [0.1.5] - 2026-12-08

### Added
- Client-side offline `.cast` (v2/v3) upload and replay.
- Non-blocking `SOCK_DGRAM` (`cmd.sock`) shell hook command capture and 4 KiB MCP operation markers for the collapsible Replay `Operations` timeline.
- Drafting UI typography (`Inter` + `JetBrains Mono`) and PATCH/MINOR version governance in `AGENTS.md`.

### Changed
- Changed default session `network_enabled` from `false` to `true` (opt-out via `--unshare-net`).

## [0.1.4] - 2026-12-07

### Added
- Native outer-PTY asciicast v2 (`.cast`) recording on `AnchorClient` with bounded buffers, resize jitter filtering, and per-file byte caps.
- In-browser `asciinema-player` v3 fixed max-canvas playback and streaming `agg` GIF export.

## [0.1.3] - 2026-12-06

### Added
- Blueprint Ivory dual-theme Web Dashboard and `⌘K` command palette.
- SEP-2640 Skills over MCP (`skills/list`, `skills/get`), MCP Resources (`skill://...`), and MCP Prompts (`zelcage-guide`, `zelcage-session-workflow`, `zelcage-debug-pane`).

## [0.1.0] - 2026-12-05

### Added
- Initial release: Linux sandbox (`systemd-run --user --scope` cgroup v2 + `bwrap` + Landlock LSM), headless `zellij-bridge-plugin` (`wasm32-wasip1`), pure-Rust `term-render` (PNG/WebP + text preview), bounded Wait engine, SQLite keyset-paginated registry, Bearer/OAuth2 JWT auth, and React 19 + `xterm.js` co-viewing terminal.

[0.2.3]: https://github.com/Ky1eYang/zelcage/releases/tag/v0.2.3
[0.2.2]: https://github.com/Ky1eYang/zelcage/releases/tag/v0.2.2
[0.2.1]: https://github.com/Ky1eYang/zelcage/releases/tag/v0.2.1
[0.2.0]: https://github.com/Ky1eYang/zelcage/releases/tag/v0.2.0
[0.1.5]: https://github.com/Ky1eYang/zelcage/releases/tag/v0.1.5
[0.1.4]: https://github.com/Ky1eYang/zelcage/releases/tag/v0.1.4
[0.1.3]: https://github.com/Ky1eYang/zelcage/releases/tag/v0.1.3
[0.1.0]: https://github.com/Ky1eYang/zelcage/releases/tag/v0.1.0
