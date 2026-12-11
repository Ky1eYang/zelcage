# zelcage

**面向 Linux 的沙盒化人机协同终端与 MCP / Web 编排平台**（`v0.2.3`）

[English](../README.md) | [简体中文](README_zh.md) · [路线图 (Roadmap)](ROADMAP.md) · [变更日志](../CHANGELOG.md) · [第三方许可声明](../THIRD_PARTY_NOTICES.md)

---

## 项目概览

`zelcage` 将**控制面**（宿主机 `zelcage-gateway`）与**执行面**（Linux 沙盒内的无头 Zellij Server）严格分离。每个会话严格对应 `1 个独立 Zellij Server = 1 个 Socket 目录 = 1 个 systemd scope`，让 AI Agent（经 MCP Streamable HTTP）与人类操作者（经浏览器终端）在同一工作空间内实时共屏协同，且互不抢焦点、互不改写视口尺寸。

### 核心能力

- **多层 Linux 沙盒隔离**：`systemd-run --user --scope`（cgroup v2 内存 / CPU / PIDs 配额与 `OOMPolicy=continue`）、`bubblewrap`（Mount / PID / IPC / UTS / Cgroup 命名空间，隐藏 `~/.ssh`、`~/.aws` 等宿主敏感目录）与不可逆的 **Landlock LSM** 规则。
- **可控网络隔离**：支持 `host`、`disabled`（`--unshare-net`）以及零外部依赖的 `restricted_egress`（内置 Unix Socket HTTP/SOCKS5 代理、防 DNS 重绑定、私网与宿主机 IP 硬护栏、纯净 `/etc/hosts` 与 `/etc/resolv.conf` 挂载，以及运行期策略热更新）。
- **无焦点干扰的后台 WASM 控制**：`zellij-bridge-plugin`（`wasm32-wasip1`）常驻无 UI 后台，通过 `zellij pipe` 完成拓扑查询、按 `pane_id` 定向写入与只读回滚读取，绝不移动人类焦点。
- **纯 Rust 轻量终端渲染与 Wait 引擎**：`zelcage-term-render` 无浏览器直接将 ANSI 网格光栅化为 PNG / WebP 与纯文本预览；统一 Wait 引擎支持 `none` / `fixed_ms` / `idle` / `regex`，全部受 `timeout_ms <= 120000` 硬上限保护。
- **原生 Asciicast 回放与 GIF 导出**：外层 PTY 原生录制标准 **asciicast v2**（`.cast`），内置防抖缩放滤波、单文件字节上限及人类命令 / MCP 操作标记；Web 端支持 `asciinema-player` v3 回放与可选 `agg` 流式 GIF 导出。
- **终端多编码双向转码**：内置基于 `encoding_rs` 的 PTY 垫片（`zc-enc` / `zc-shell`），支持 `gbk`、`gb18030`、`shift_jis`、`euc-jp`、`big5` 等传统编码与 `OSC 7770` 热切换，`utf-8` 零开销直通。
- **单二进制统一打包**：通过 `crates/gateway/build.rs`，一条 `cargo build --release -p zelcage-gateway` 即可编译并内嵌 WASM 插件、`zelcage-sandbox-init` 与 `web/dist`。

---

## 快速开始

### 环境要求

- **操作系统**：Linux（支持非特权 User Namespace、cgroup v2 含 `cpu`/`memory`/`pids`、`systemd --user`、Landlock LSM 及可写 `XDG_RUNTIME_DIR`）。
- **运行时工具**（位于 `PATH`）：`bubblewrap`（`bwrap`）、`systemd-run`、`zellij`（`>= 0.46`），可选 `agg`（用于 GIF 导出）。
- **构建工具**：Rust stable（Edition 2024，含 `wasm32-wasip1` target、`clippy`、`rustfmt`，见 [rust-toolchain.toml](../rust-toolchain.toml)）与 Node.js + `pnpm`（用于内嵌 Web 前端）。

先执行宿主机前置校验：

```bash
bash scripts/preflight.sh
```

### 安装与运行

```bash
# 通过 Cargo (crates.io) 安装（自动安装 `zelcage` 与 `zelcage-sandbox-init`）
cargo install zelcage

# 或通过 cargo-binstall 直接拉取预编译 Linux 二进制
cargo binstall zelcage

# 启动（自动生成随机 Bearer Token 并打印在启动横幅中）
zelcage
```

或从源码构建：

```bash
# 通过 build.rs 自动构建并内嵌 WASM / Web UI，同时产出 zelcage 与 zelcage-sandbox-init
cargo build --release -p zelcage
./target/release/zelcage
```

浏览器打开 `http://127.0.0.1:7681` 访问 Web Dashboard，或将 MCP 客户端连接至 `http://127.0.0.1:7681/mcp`。

#### 开发与快速迭代

```bash
# 跳过 WASM / Web 构建，快速执行纯 Rust 检查与测试
ZELCAGE_SKIP_BUNDLE=1 cargo clippy --workspace --all-targets -- -D warnings
ZELCAGE_SKIP_BUNDLE=1 cargo test --workspace

# WASM 插件检查
cargo clippy -p zelcage-zellij-bridge-plugin --target wasm32-wasip1 -- -D warnings

# 前端热重载开发模式（Vite 自动代理 /api、/mcp、/ws 至 Gateway）
ZELCAGE_SKIP_BUNDLE=1 cargo run -p zelcage -- --no-token
cd web && pnpm dev
```

离线或 CI 构建可通过 `ZELCAGE_PREBUILT_WASM`、`ZELCAGE_PREBUILT_WEB_DIR` 注入预构建产物；传入 `--no-default-features` 可编译不含内嵌资源的轻量二进制。

---

## 常用配置参数

| 参数 | 环境变量 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `--listen` | `ZELCAGE_LISTEN` | `127.0.0.1:7681` | 监听地址（无 TLS 时建议仅绑定回环） |
| `--token` | `ZELCAGE_TOKEN` | 随机 32 位 Hex | API / WS / MCP Bearer 鉴权令牌（手传需 ≥ 16 字节） |
| `--no-token` | `ZELCAGE_NO_TOKEN` | `false` | 关闭 Bearer 鉴权（仅建议本机可信回环使用） |
| `--workspace-root` | `ZELCAGE_WORKSPACE_ROOT` | `$HOME/.zelcage` | 相对/自动创建工作区的根目录 |
| `--allowed-root` | — | `[workspace-root]` | 追加允许挂载的根目录（可重复指定） |
| `--default-network-mode` | `ZELCAGE_DEFAULT_NETWORK_MODE` | `host` | 默认网络模式（`host`、`restricted_egress`、`disabled`） |
| `--egress-allow-public-internet` | `ZELCAGE_EGRESS_ALLOW_PUBLIC_INTERNET` | `true` | `restricted_egress` 下是否允许公网出口 |
| `--egress-allow-loopback-port` | `ZELCAGE_EGRESS_ALLOW_LOOPBACK_PORT` | 无 | `restricted_egress` 允许访问的宿主回环端口上限 |
| `--egress-deny-cidr` | `ZELCAGE_EGRESS_DENY_CIDR` | 无 | `restricted_egress` 额外禁止的 CIDR（可重复/逗号分隔） |
| `--default-encoding` | `ZELCAGE_DEFAULT_ENCODING` | `utf-8` | 新建会话默认终端编码 |
| `--recordings-dir` | `ZELCAGE_RECORDINGS_DIR` | `<workspace-root>/recordings` | `.cast` 录制文件持久化目录 |
| `--max-recording-bytes` | `ZELCAGE_MAX_RECORDING_BYTES` | `104857600` (100 MiB) | 单会话 `.cast` 体积硬上限 |
| `--agg-bin` | `ZELCAGE_AGG_BIN` | 自动探测 `PATH` | 可选 `agg` 路径（用于 GIF 导出） |
| `--cors-origin` | `ZELCAGE_CORS_ORIGIN` | `*` | 允许跨域的 Origin（传 `none` 禁用） |
| `--plugin-wasm` / `--init-bin` / `--web-dir` | `ZELCAGE_{PLUGIN_WASM,INIT_BIN,WEB_DIR}` | 内嵌产物 | 显式指定外部路径以覆盖内嵌资源 |
| `--oauth2-*` | `ZELCAGE_OAUTH2_*` | 关闭 | 可选 `/mcp` OAuth2 JWT 校验（含 RFC 9728 元数据） |

---

## MCP 与 HTTP 接口

`/mcp` 实现 **MCP Streamable HTTP**，内置 **SEP-2640 Skills over MCP**（`skill://index.json`、`skill://zelcage-sandbox/SKILL.md`、`skill://zelcage-troubleshooting/SKILL.md`）、**Resources** 与 **Prompts**（`zelcage-guide`、`zelcage-session-workflow`、`zelcage-debug-pane`）。全部 9 个工具均凭 `session_id` 无状态寻址（无 `attach` 工具）：

- **会话生命周期**：`create_session`、`close_session`
- **只读观测**：`get_topology`、`snapshot`、`screenshot`
- **交互与等待**：`send_input`、`run_command`（默认 `capture_exit_code: false`）、`wait_for`
- **布局管理**：`action`（`new_pane`、`close_pane`、`new_tab` 支持预设布局或原始 KDL、`close_tab`、`rename_pane`、`rename_tab`）

### HTTP / WebSocket 端点

- `GET /healthz`、`GET /api/info`、`GET /.well-known/oauth-protected-resource`
- `GET/POST /api/sessions`、`GET/DELETE /api/sessions/{id}`
- `GET/PUT /api/settings/network`、`GET/PATCH /api/sessions/{id}/network`
- `GET /api/recordings`、`GET/DELETE /api/recordings/{id}`、`GET /api/recordings/{id}/cast`、`POST /api/recordings/{id}/gif`
- `GET /ws/session/{id}`（Bearer Header 或 `Sec-WebSocket-Protocol: zelcage.v1, bearer.<token>`）
- `GET/POST /mcp`

---

## 贡献与开源许可

- 工程规范与安全漏洞上报请参见 [CONTRIBUTING.md](../CONTRIBUTING.md)、[AGENTS.md](../AGENTS.md) 与 [SECURITY.md](../SECURITY.md)。
- 本项目采用 **MIT**（[LICENSE-MIT](../LICENSE-MIT)）与 **Apache-2.0**（[LICENSE-APACHE](../LICENSE-APACHE)）双许可；上游依赖协议声明（含 `zellij-bridge-plugin.wasm` 中的 MPL-2.0 组件）详见 [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md)。
