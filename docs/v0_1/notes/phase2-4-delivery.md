# v0.1 Phase 2–4 实施与交付验收记录

状态：✅ 已完成并通过四层验收门禁（Gate 1–4）。

## 交付清单

| 模块 | 实现内容 | 关键文件 |
| --- | --- | --- |
| **Pre-flight** | 宿主机内核 / Cgroup v2 / Landlock / `bwrap` / `systemd-run` / `zellij ≥ 0.46` / `XDG_RUNTIME_DIR` 校验脚本 | [scripts/preflight.sh](file:///home/kyle/项目/zelcage/scripts/preflight.sh) |
| **Phase 2: `term-render`** | 纯安全 Rust（`unsafe_code = "forbid"`）ANSI → PNG / WebP 光栅化与纯文本预览；Dark/Light 主题 + xterm-256 + 24-bit RGB；2048 项有界字形缓存 | [raster.rs](file:///home/kyle/项目/zelcage/crates/term-render/src/raster.rs), [palette.rs](file:///home/kyle/项目/zelcage/crates/term-render/src/palette.rs) |
| **Phase 2: Wait Engine** | `IdleTracker`（代数 + 时间戳 O(1)）+ `IncrementalMatcher`（仅增量匹配新行 + 4 行重叠窗口 + 8 KiB 部分行上限）；4 种模式（`none` / `fixed_ms` / `idle` / `regex`）均受 `timeout_ms`（≤ 120s）硬约束；订阅前置消除竞态 | [wait.rs](file:///home/kyle/项目/zelcage/crates/gateway/src/wait.rs), [keys.rs](file:///home/kyle/项目/zelcage/crates/gateway/src/keys.rs) |
| **Phase 3: Gateway & MCP** | `SessionDb`（SQLite WAL + `idx_sessions_state_id` keyset 分页）、`RenderPool`（FIFO `Semaphore` + `spawn_blocking` + RAII 归还）、每会话 1 个常驻监督 Actor（1s cgroup 采样 + 幂等销毁 + 启动残留对账）、`rmcp` Streamable HTTP (`/mcp`) 全部 9 个工具（无 `attach`）、PTY WebSocket (`/ws/session/:id`)、Bearer + 可选 OAuth2 JWT + `/.well-known/oauth-protected-resource` | [session.rs](file:///home/kyle/项目/zelcage/crates/gateway/src/session.rs), [mcp.rs](file:///home/kyle/项目/zelcage/crates/gateway/src/mcp.rs), [auth.rs](file:///home/kyle/项目/zelcage/crates/gateway/src/auth.rs), [db.rs](file:///home/kyle/项目/zelcage/crates/gateway/src/db.rs), [ws.rs](file:///home/kyle/项目/zelcage/crates/gateway/src/ws.rs) |
| **Phase 4: Web UI** | React 19 + TypeScript 严格模式 + TanStack Query + Tailwind v4：`Dashboard` 支持创建/销毁会话、实时 cgroup 内存/CPU/PIDs 监控与 keyset 分页；`SessionTerminal` 基于 `@xterm/xterm` + `ResizeObserver` 节流 + 指数退避重连 + `SIGWINCH` 全屏重绘 | [Dashboard.tsx](file:///home/kyle/项目/zelcage/web/src/pages/Dashboard.tsx), [SessionTerminal.tsx](file:///home/kyle/项目/zelcage/web/src/pages/SessionTerminal.tsx), [api.ts](file:///home/kyle/项目/zelcage/web/src/lib/api.ts) |

## 工程决策记录

1. **`sqlx = "0.7.4"` 统一工作区锁文件**：`zellij-tile 0.46.1` 通过 `zellij-utils` 间接依赖 `rusqlite 0.30.0`（`libsqlite3-sys ^0.27.0`），而 `sqlx 0.9` 要求 `libsqlite3-sys >= 0.30.1`。采用 `sqlx 0.7.4` 与之共享 `libsqlite3-sys 0.27.0`，保持单 Cargo Workspace 与 `cargo test --workspace` 一致性。
2. **Scope `OOMPolicy=continue`**：systemd 262 的 `--scope` 默认 `OOMPolicy=stop`，会导致单个子进程触发 OOM 时整组 scope 被杀死。在 `sandbox-runner` 中显式设置 `-p OOMPolicy=continue`，确保仅沙盒内越界子进程被 OOM Killer 终止，Zellij Server 与 Gateway 保持响应。
3. **Anchor 首帧就绪握手**：`attach_anchor` 在首次 `ping` 前先等待最多 2s 接收 `AnchorClient` 首帧 PTY 输出，并将单次 `ping` 探测超时收紧至 2s，将 `create_session` 启动耗时从 ~10.2s 缩短到亚秒级。

## 四层验收结果

* **Layer 1（无依赖单测，`cargo test --workspace`）**：`protocol`、`sandbox-runner`、`term-render`（含 PNG/WebP 解码与性能校验）、`zellij-bridge-plugin`、`gateway`（`unit_wait_engine`、`unit_auth` 及库内单测）全部通过。
* **Layer 2（真实 Linux 沙盒，`linux_sandbox_e2e`）**：文件系统隔离、网络隔离（`network_enabled: false`）、跨会话隔离、Cgroup 上限（`memory_max_mb: 256` OOM + `tasks_max: 64` fork 限制）、彻底销毁（`nohup sleep` 无孤儿残留）全部通过。
* **Layer 3（真实 Gateway + MCP + WS，`integration_mcp`）**：全量 9 个 MCP 工具（无 `attach`）、双 Pane 无焦点写入、只读 `snapshot`/`screenshot` 视口零跳动、`send_input` (`Ctrl+c`) 与 `run_command`（`capture_exit_code: false/true`）、`wait` 4 模式及硬超时、WebSocket 人机协同接管（`Continue? [y/n]`）、OAuth2 JWT 与元数据端点、零残留销毁全部通过。
* **Layer 4（Playwright 真实浏览器共屏，`web/e2e/co_screen.spec.ts`）**：Dashboard 登录/创建/cgroup 监控/销毁、浏览器 xterm 与 MCP 并发共屏无抢焦点/无视口跳动、人机接管、销毁清理全部通过。
