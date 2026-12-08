# zelcage

面向 Linux 的 Zellij 沙盒化人机协同终端与 MCP / Web 编排平台（v0.1.5）。

---

## 1. 项目概要

`zelcage` 将**控制面（Gateway，宿主机）**与**执行面（Zellij Server，沙盒内）**严格分离。遵循 Zellij 原生的 **1 Session = 1 独立 Server = 1 Socket 目录 = 1 systemd scope** 模型，为 AI Agent（通过 MCP Streamable HTTP）与人类操作者（通过浏览器终端）提供隔离、可观测、互不抢焦点的人机共屏协同工作空间。

### 核心特性

* **多层 Linux 沙盒隔离**：每个会话由 `systemd-run --user --scope`（Cgroup v2 限制内存 / CPU / 进程数，并配置 `OOMPolicy=continue`）、`bubblewrap`（Mount / PID / IPC / UTS / Cgroup Namespace，默认开启网络，支持手动关闭启用 `--unshare-net` 断网，屏蔽 `~/.ssh`、`~/.aws` 等宿主敏感目录）及不可逆的 **Landlock LSM** 规则共同隔离。
* **无焦点干扰的后台 WASM 插件**：随会话配置自动加载 `zellij-bridge-plugin`（`wasm32-wasip1`），不占用可见分屏；Gateway 通过 `AnchorClient`（每会话唯一常驻 PTY `zellij attach`）保活插件、固定视口尺寸，并经 `zellij pipe` 完成拓扑查询、无焦点定向写入与只读回滚读取。
* **外层 PTY 原生录制与自适应画布回放**：`AnchorClient` 原生将完整多 Pane/Tab/状态栏输出流与真实视口缩放记录为标准 **asciicast v2（`.cast`）**（自动过滤重绘抖动、支持脱敏 MCP 章节标记与单文件字节上限），Web 端内置 `asciinema-player` v3 固定最大画布回放，并支持通过 `agg` 流式预处理（最大画布 + 可选“先大后小”残影清屏 + Nerd Font 配置）导出高质量 GIF。
* **无浏览器轻量终端渲染**：`term-render` 基于 `vt100` + `cosmic-text` + `tiny-skia` + `image-webp` 直接将 ANSI 屏幕状态渲染为 PNG / WebP（Base64）与纯文本预览，严禁改变人类视口尺寸。
* **统一 Wait 引擎**：为 `send_input`、`run_command` 和 `wait_for` 提供 `none`、`fixed_ms`、`idle`（O(1) 代数+时间戳静默检测）、`regex`（增量匹配视口变化行）四种等待策略，全部受 `timeout_ms`（≤ 120,000ms）硬上限保护，并采用先订阅后写入避免输出竞态。
* **Web + MCP 双入口与鉴权**：在同一 `axum` 端口提供 React 19 + `@xterm/xterm` Dashboard/终端，以及 `rmcp` Streamable HTTP MCP 服务端（`/mcp`）；支持 Bearer Token 与可选的 OAuth2 JWT 校验（含 RFC 9728 `/.well-known/oauth-protected-resource`）。

### 目录结构

| 路径 | 说明 |
| --- | --- |
| [`crates/protocol`](file:///home/kyle/项目/zelcage/crates/protocol) | Gateway、WASM 插件与前端共享的 DTO、ID 新类型与 JSON Schema（无 IO / 无 async） |
| [`crates/sandbox-runner`](file:///home/kyle/项目/zelcage/crates/sandbox-runner) | Cgroup v2 + `bwrap` + Landlock 沙盒启动器、`zelcage-sandbox-init`、`AnchorClient` 与 `ZellijCtl` |
| [`crates/zellij-bridge-plugin`](file:///home/kyle/项目/zelcage/crates/zellij-bridge-plugin) | `wasm32-wasip1` 无 UI 后台插件，提供 `ping` / `topology` / 定向 `write` / `scrollback` |
| [`crates/term-render`](file:///home/kyle/项目/zelcage/crates/term-render) | 纯安全 Rust ANSI 网格解析 → PNG / WebP 光栅化与纯文本预览 |
| [`crates/gateway`](file:///home/kyle/项目/zelcage/crates/gateway) | `axum` 控制面：SQLite 注册表、`rmcp` `/mcp`、PTY WebSocket 桥接、Wait 引擎、Bearer/OAuth2 鉴权 |
| [`web/`](file:///home/kyle/项目/zelcage/web) | React 19 + TypeScript + Tailwind CSS v4 + `@xterm/xterm`。Blueprint Ivory 双主题（Warm Ivory / Matte Charcoal，Light / Dark / Auto）Dashboard 与交互终端 |
| [`scripts/preflight.sh`](file:///home/kyle/项目/zelcage/scripts/preflight.sh) | 宿主机 Linux 沙盒依赖与内核能力前置校验脚本 |
| [`docs/v0_1/`](file:///home/kyle/项目/zelcage/docs/v0_1) | 产品计划、验收门禁（`acceptance.md`）与各阶段实施记录 |

---

## 2. 如何开始

### 环境要求

* **操作系统**：Linux（支持非特权 User Namespace、Cgroup v2 含 `cpu`/`memory`/`pids` 控制器、`systemd --user`、Landlock LSM；`XDG_RUNTIME_DIR` 已设置且可写）
* **系统工具**：`bubblewrap`（`bwrap`）、`systemd-run`、`zellij`（`>= 0.46`，且在 `PATH` 中）
* **构建工具**：
  * Rust `stable`（Edition 2024，需安装 `wasm32-wasip1` target、`clippy`、`rustfmt`，见 [`rust-toolchain.toml`](file:///home/kyle/项目/zelcage/rust-toolchain.toml)）
  * Node.js 与 `pnpm`（用于构建 `web/` 前端）

### 运行前置校验

在仓库根目录执行：

```bash
bash scripts/preflight.sh
```

若各项均为 `OK`，即可开始编译与运行。

---

## 3. 编译方式

### 编译后端与沙盒组件

```bash
# 1. 编译后台 WASM 插件（必需，Release 优化）
cargo build -p zellij-bridge-plugin --target wasm32-wasip1 --profile release-wasm

# 2. 编译沙盒 init 进程与 Gateway 服务（开发模式去掉 --release 即可）
cargo build --release -p sandbox-runner --bin zelcage-sandbox-init -p gateway --bin zelcage-gateway
```

编译产物位于：
* WASM 插件：`target/wasm32-wasip1/release-wasm/zellij-bridge-plugin.wasm`
* 沙盒 init：`target/release/zelcage-sandbox-init`（或 `target/debug/zelcage-sandbox-init`）
* Gateway：`target/release/zelcage-gateway`（或 `target/debug/zelcage-gateway`）

### 编译前端

```bash
cd web
pnpm install
pnpm build
```

静态产物输出到 `web/dist/`。

### 代码检查与测试

```bash
# 格式与 Clippy（要求零警告）
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p zellij-bridge-plugin --target wasm32-wasip1 -- -D warnings

# Layer 1：无外部依赖的单元测试（protocol / term-render / Wait 引擎 / 鉴权等）
cargo test --workspace

# Layer 2 & 3：真实 Linux 沙盒与 Gateway/MCP 端到端测试（需先编译 wasm 与 init）
cargo test --workspace -- --ignored --test-threads=1

# Layer 4：前端检查与 Playwright 浏览器共屏测试（需先编译 web/dist、gateway、init 与 wasm）
cd web && pnpm lint && pnpm typecheck && pnpm test:e2e
```

---

## 4. 启动与使用方式

### 启动 Gateway

```bash
# 最简启动（自动生成随机 Token 并在首屏打印，默认 CORS = *，默认 workspace 根目录 = ~/.zelcage）
./target/release/zelcage-gateway --web-dir web/dist

# 或手动指定静态 Token / 无鉴权（仅本机回环调试）
./target/release/zelcage-gateway --token "replace-with-at-least-16-char-secret" --web-dir web/dist
./target/release/zelcage-gateway --no-token --web-dir web/dist
```

> 默认将 `$HOME/.zelcage` 作为 `workspace` 根目录；创建会话时可直接传相对路径（如 `"my-app"`，不存在会自动创建）或省略 `workspace`（自动生成以会话名/ID 命名的目录），仍排除 `~/.ssh`、`~/.aws` 等敏感目录。如需额外放行根目录，可重复传入 `--allowed-root <DIR>`。

#### 常用参数与环境变量

| 参数 | 环境变量 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `--listen` | `ZELCAGE_LISTEN` | `127.0.0.1:7681` | 监听地址（无 TLS 时建议仅绑定回环） |
| `--token` | `ZELCAGE_TOKEN` | 自动生成 32 位随机 Token | Dashboard API / WS / MCP Bearer 鉴权令牌（手传需 ≥ 16 字节，启动首屏会展示随机 Token） |
| `--no-token` | `ZELCAGE_NO_TOKEN` | `false` | 显式关闭 Bearer 鉴权（仅建议本机可信环境使用） |
| `--db-path` | `ZELCAGE_DB` | `$XDG_RUNTIME_DIR/zellij-gw/gateway.db` | SQLite 会话注册表路径 |
| `--plugin-wasm` | `ZELCAGE_PLUGIN_WASM` | 自动探测 `target/wasm32-wasip1/...` | `zellij-bridge-plugin.wasm` 路径 |
| `--init-bin` | `ZELCAGE_INIT_BIN` | 自动探测同级目录或 `target/` | `zelcage-sandbox-init` 路径 |
| `--web-dir` | `ZELCAGE_WEB_DIR` | 无 | 前端静态文件目录（提供后开启 SPA 托管） |
| `--workspace-root` | `ZELCAGE_WORKSPACE_ROOT` | `$HOME/.zelcage` | 相对/自动生成 `workspace` 的默认根目录（可自动创建，便于追溯） |
| `--allowed-root` | — | 仅包含 `workspace-root` | 追加允许挂载为 `workspace` 的根目录（可多次指定） |
| `--cors-origin` | `ZELCAGE_CORS_ORIGIN` | `*` | 允许跨域访问的浏览器 Origin（可逗号分隔或多次指定；传 `none` 禁用；支持 Private Network Access） |
| `--recordings-dir` | `ZELCAGE_RECORDINGS_DIR` | `<workspace-root>/recordings` | 持久化 `.cast` 录制文件目录（会话销毁后仍可回放） |
| `--max-recording-bytes` | `ZELCAGE_MAX_RECORDING_BYTES` | `104857600` (100 MiB) | 单会话 `.cast` 体积硬上限（超限自动截断不影响会话） |
| `--agg-bin` | `ZELCAGE_AGG_BIN` | 自动探测 `PATH` 中的 `agg` | 可选 `agg` 路径；未安装时 `.cast` 录制与 Web 回放仍正常可用 |
| `--agg-font-family` | `ZELCAGE_AGG_FONT_FAMILY` | Nerd Font 优先回退链 | 传给 `agg --font-family` 的字体族，保障 Zellij 状态栏图标保真 |
| `--agg-font-dir` | `ZELCAGE_AGG_FONT_DIR` | 无 | 可选自定义字体目录（`agg --font-dir`） |
| `--oauth2-issuer` | `ZELCAGE_OAUTH2_ISSUER` | 关闭 | 启用 `/mcp` 的 OAuth2 JWT 校验并暴露元数据端点 |
| `--oauth2-audience` | `ZELCAGE_OAUTH2_AUDIENCE` | — | 启用 OAuth2 时必填，校验 JWT `aud` |
| `--oauth2-resource-url` | `ZELCAGE_OAUTH2_RESOURCE_URL` | `http://<listen>/mcp` | 写入 RFC 9728 元数据的 `resource` 字段 |
| `--oauth2-jwt-secret` | `ZELCAGE_OAUTH2_JWT_SECRET` | — | HS256 验签密钥（与公钥文件二选一） |
| `--oauth2-jwt-public-key` | `ZELCAGE_OAUTH2_JWT_PUBLIC_KEY` | — | RS256 PEM 公钥文件路径 |

### 使用 Web Dashboard 与共屏终端

1. 启动 Gateway（带 `--web-dir web/dist`）后，浏览器访问 `http://127.0.0.1:7681`。
2. 默认模式下输入启动首屏显示的随机 Token（若使用 `--no-token` 则无需登录直接进入）登录 Dashboard：
   * **Workspace** 为可选项：可直接填写相对子目录名（如 `my-work`，自动在 `~/.zelcage/` 下创建），或留空由系统自动生成可追溯目录；填写可选名称、初始终端行列数与 Cgroup 配额后点击 **Create** 创建沙盒会话。
   * 表格实时显示会话状态及 Cgroup 内存、CPU 时间与 PIDs 读数，点击 **Destroy** 可彻底清理会话进程树与 Socket 目录。
3. 点击表格中的会话 ID 进入 `/session/:session_id`，即可通过 `xterm.js` 实时交互；此时 MCP Agent 对同一会话其他 Pane 的操作不会抢占你的焦点或改变窗口尺寸。

#### 前端开发热重载模式

```bash
# 终端 1：启动 Gateway（无需 --web-dir，默认自动生成 Token 或传 --no-token）
cargo run -p gateway --bin zelcage-gateway -- --no-token

# 终端 2：启动 Vite 开发服务器（自动代理 /api、/mcp、/ws 到 ZELCAGE_GATEWAY）
cd web && pnpm dev
```

### 使用 MCP Server（`/mcp`）

`/mcp` 端点实现 **MCP Streamable HTTP**（v0.1.5），支持 **Skills over MCP（SEP-2640，`io.modelcontextprotocol/skills`）**、**MCP Resources** 与 **MCP Prompts**，无 `attach` 工具，所有操作均通过 `session_id`（及 `tab_id` / `pane_id`）无状态寻址。

#### 暴露的 9 个工具

* **会话生命周期**：`create_session`、`close_session`
* **只读观测（不改视口、不抢焦点）**：`get_topology`、`snapshot`、`screenshot`（PNG / WebP Base64 + 纯文本预览）
* **交互与执行**：`send_input`（原始文本或控制键如 `Ctrl+c`，不自动回车）、`run_command`（自动换行，默认 `capture_exit_code: false`）、`wait_for`
* **布局管理**：`action`（`new_pane` 自动锁定标题、`close_pane`、`new_tab` 支持 `layout` 预设如 `left_right_stack` / `two_col` / `grid_2x2` 或原始 KDL、`close_tab`、`rename_pane`、`rename_tab`）

> **工具描述约定**：共有参数（`session_id`、`tab_id`、`pane_id`、`wait`）在 JSON Schema 中保留精简说明，完整语义与操作示范放在 MCP Prompts 与内嵌 Skills 中；每个工具的独有参数在各自 JSON Schema 中保留详尽说明。

#### Skills over MCP 与 MCP Prompts

* **Skills（`skills/list`、`skills/get`、`resources/directory/read`、`resources/read`）**：
  * `skill://index.json`：所有内置 Skill 与参考/示例资源的轻量目录索引。
  * `skill://zelcage-sandbox/SKILL.md`：Zellij 沙盒操作规范、共有参数详解（`references/parameters.md`）、人工可观测/透明工作准则（`references/zellij-observability.md`）与多窗格/交互式 TUI 示例（`examples/multi-pane-dev.md`、`examples/interactive-tui.md`）。
  * `skill://zelcage-troubleshooting/SKILL.md`：卡死/超时/OOM/断网排障手册及恢复示例（`examples/recover-stuck-pane.md`）。
* **Prompts（`prompts/list`、`prompts/get`）**：
  * `zelcage-guide`：完整操作指南与共有参数手册（支持 `focus`: `all | parameters | observability | examples`）。
  * `zelcage-session-workflow`：生成带命名窗格、前台可见执行的透明沙盒任务执行提示词。
  * `zelcage-debug-pane`：生成保留历史回滚的窗格诊断与恢复检查单。

#### 快速测试（`curl`）

```bash
TOKEN="<启动首屏显示的随机 Token>"

# 列出可用工具
curl -sS http://127.0.0.1:7681/mcp \
  -H "Authorization: Bearer $TOKEN" \
  -H "Accept: application/json, text/event-stream" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}'

# 创建一个沙盒会话（相对路径会自动创建于 ~/.zelcage/zc-demo；省略 workspace 则自动生成目录）
curl -sS http://127.0.0.1:7681/mcp \
  -H "Authorization: Bearer $TOKEN" \
  -H "Accept: application/json, text/event-stream" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"create_session","arguments":{"name":"demo","workspace":"zc-demo"}}}'
```

### HTTP / WebSocket 端点一览

* `GET /healthz`：健康检查（无需鉴权，返回 `ok`）。
* `GET /api/info`：网关版本、鉴权模式与 GIF 导出可用性元数据（无需鉴权，返回 `{ "version", "auth_required", "gif_export_available" }`）。
* `GET /.well-known/oauth-protected-resource`：启用 OAuth2 时返回 RFC 9728 保护资源元数据（未启用返回 `404`）。
* `GET / POST /api/sessions`、`GET / DELETE /api/sessions/{id}`：会话分页列表、创建（默认 `record: true`）、查询与销毁（需 `Authorization: Bearer <token>`）。
* `GET /api/recordings`、`GET / DELETE /api/recordings/{id}`、`GET /api/recordings/{id}/cast`、`POST /api/recordings/{id}/gif`：录制归档分页、元数据、原始 `.cast` 流式下载与基于 `agg` 的固定最大画布 GIF 导出（需 Bearer Token）。
* `GET /ws/session/{id}`：终端 PTY WebSocket 桥接（通过 `Authorization: Bearer <token>` 或 `Sec-WebSocket-Protocol: zelcage.v1, bearer.<token>` 鉴权）。
* `POST / GET /mcp`：MCP Streamable HTTP 端点。
