# AGENTS.md — zelcage（Zellij Sandbox & MCP/Web Orchestration Platform）

本文件是所有 AI Agent / 贡献者在本仓库工作的**强制规范**。动手前先读完；与其他文档冲突时以本文件为准（产品需求以 `docs/v0_1/plans/` 为准）。

---

## 1. 项目速览

| 位置 | 角色 |
| --- | --- |
| `crates/protocol` | Gateway / WASM 插件 / 前端共享 DTO 与 JSON Schema（`serde` + `schemars`），**无 IO、无 async** |
| `crates/sandbox-runner` | cgroup v2（`systemd-run --user --scope`）+ `bwrap` + Landlock，拉起/销毁无头 Zellij Server |
| `crates/zellij-bridge-plugin` | `wasm32-wasip1` 无 UI 后台插件，经 `zellij pipe` 提供拓扑与无焦点定向写入 |
| `crates/term-render` | ANSI 网格解析 → PNG/WebP + 纯文本预览（纯 CPU，同步 API） |
| `crates/gateway` | `axum` + `tokio`、`rmcp` Streamable HTTP（`/mcp`）、鉴权、SQLite 注册表、PTY 桥接、Wait 引擎 |
| `web/` | React + TypeScript + `@xterm/xterm` + Tailwind CSS |

控制面（Gateway，沙盒外）与执行面（Zellij Server，沙盒内）**严格分离**：1 Session = 1 独立 Zellij Server = 1 Socket 目录 = 1 systemd scope。

### 常用命令

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
# WASM 插件（host 构建只编译纯逻辑；zellij-tile 仅在 wasm 目标链接）
cargo clippy -p zellij-bridge-plugin --target wasm32-wasip1 -- -D warnings
cargo build -p zellij-bridge-plugin --target wasm32-wasip1 --profile release-wasm
# Phase 1 端到端冒烟（需要 bwrap / systemd --user / zellij）
cargo build -p sandbox-runner --bin zelcage-sandbox-init
cargo run -p sandbox-runner --example smoke -- /tmp/zc-ws
# 前端
cd web && pnpm install && pnpm lint && pnpm typecheck && pnpm build
```

提交前以上命令必须全部通过（零 warning）。

---

## 2. 复杂度红线（最高优先级）

### 2.1 增量资源 O(1)

任何**随时间/事件持续发生**的操作（收到一帧 PTY 输出、一次插件事件、一次 MCP 调用、一次 WS 消息、一次轮询 tick），其**新增**的内存、CPU、文件句柄、任务数、锁持有时长都必须是 **O(1)**（与会话数 N、历史长度、输出总量无关）。

- **所有缓冲必须有界**：PTY 输出、回滚历史、日志、事件队列一律使用固定容量环形缓冲（`VecDeque` + 上限 / `tokio::sync::broadcast` 固定容量 / `mpsc::channel(cap)`）。**禁止** `unbounded_channel`、无上限 `Vec::push`、无上限 `String` 拼接。
- **增量处理，不重算全量**：Wait 引擎的 `idle` 检测基于“最近一次变化时间戳 + 代数计数器（generation）”，**不得**在每帧上比较整屏；`regex` 匹配只对**新增行 + 有界重叠窗口**（例如上一批尾部 `k` 行）进行，禁止每次对完整 scrollback 重新匹配。
- **每会话固定开销**：每个会话的常驻任务数为常数（如：1 个 PTY reader、1 个 cgroup 采样），**禁止**按“每请求/每订阅者”派生不回收的任务。
- 慢消费者（WS 客户端、MCP 等待者）**丢弃/降级**而不是让生产者堆积：`broadcast` 的 `Lagged` 要处理为“重新同步一次全屏快照”。
- 新增 ID 分配用单调计数器或 UUID v7，**不得**通过扫描现有集合寻找空闲 ID。

### 2.2 全量扫描 O(log N)

需要“查找/定位”的路径必须走索引，目标 **O(1)（哈希）或 O(log N)（有序结构）**：

- 会话注册表：内存索引 `HashMap<SessionId, Arc<SessionHandle>>`（或 `DashMap`/分片锁），**禁止**遍历 `Vec` 查找。
- 拓扑缓存（插件内）：`BTreeMap<TabId, BTreeMap<PaneId, PaneInfo>>` + `HashMap<PaneId, TabId>` 反向索引，按 `pane_id` 定位为 O(log N)/O(1)。
- SQLite：所有 `WHERE`/`ORDER BY` 列必须有索引（主键或 `CREATE INDEX`），列表接口必须**分页（keyset pagination，`WHERE id > ? LIMIT ?`）**，禁止 `OFFSET` 大分页与无 `LIMIT` 查询。
- 需要按时间过期/超时的对象：用 `tokio::time` 定时器 / `DelayQueue` / `BinaryHeap`，**禁止**周期性全表扫描找过期项。
- 确实**必须**枚举全部元素的接口（如 Dashboard 列出所有会话、`get_topology` 返回全部 Pane）：输出本身就是 O(N)，此时要求**分页或上限**，且枚举过程**不持有全局锁**（先克隆 `Arc` 快照再释放锁）。
- PR 描述中新增数据结构/查询需注明其时间与空间复杂度。

---

## 3. 异步与并发规范（死锁 / 饥饿 / 泄漏）

### 3.1 锁

- **绝不跨 `.await` 持有同步锁**（`std::sync::Mutex`/`parking_lot`）。clippy 的 `await_holding_lock`、`await_holding_refcell_ref` 设为 deny。
- 优先**消息传递（actor 模式）**而非共享可变状态：每个会话一个 actor 任务持有其可变状态，外部通过有界 `mpsc` + `oneshot` 请求响应。
- 必须持有多把锁时，**固定全局加锁顺序**：`Registry` → `Session` → `Pane`，并在代码注释中声明；禁止反向获取。
- 临界区只做 O(1) 的内存操作：**禁止在持锁期间做 IO、spawn 子进程、调用 `zellij pipe`、访问 SQLite、发送到可能阻塞的 channel**。
- `tokio::sync::Mutex` 仅在确实需要跨 await 持有时使用，且需注释原因。

### 3.2 阻塞与饥饿

- 异步上下文内**禁止阻塞调用**：同步文件 IO、`std::process::Command::output()`、`portable-pty` 的阻塞读写、CPU 密集渲染（`term-render`）、`std::thread::sleep`。这些一律走 `tokio::task::spawn_blocking` 或专用线程，并以 `Semaphore` 限制并发（渲染并发默认 ≤ CPU 核数）。
- 外部进程使用 `tokio::process::Command`，并设置 `kill_on_drop(true)`。
- 长循环（例如解析大块 ANSI）每处理固定量数据后 `tokio::task::yield_now()`，或放入 blocking 线程，避免饿死同 worker 其他任务。
- **公平性**：多会话共享资源（渲染池、SQLite 连接池、`zellij pipe` 调用）使用 `Semaphore`（tokio 的 Semaphore 为 FIFO 公平）限流；单个会话的并发请求数也要有上限，防止一个会话饿死其它会话。

### 3.3 超时、取消与背压

- **每一个外部交互都必须有超时**：`zellij pipe`、子进程、SQLite、HTTP 出站、Wait 引擎（`timeout_ms` 默认 10000，硬上限 120000）。使用 `tokio::time::timeout`。
- 代码必须**取消安全（cancel-safe）**：`tokio::select!` 分支中只用取消安全的 future；请求被客户端取消（连接断开 / MCP cancel）时，相关等待者与临时资源必须被 drop 并清理。
- 后台任务统一由 `tokio_util::task::TaskTracker` + `CancellationToken` 管理，支持优雅关停；**禁止** fire-and-forget 的 `tokio::spawn` 而无持有者。
- `JoinHandle` 的 panic 必须被观察并记录（不要静默吞掉）。
- channel 一律有界；发送端在满时选择 `try_send` + 丢弃/合并，或带超时的 `send`，**禁止**在 actor 内部向自己的上游做阻塞 `send`（环形等待 → 死锁）。

### 3.4 进程与资源生命周期

- 会话销毁必须**幂等**，顺序：标记 `Closing` → 停止 scope / 写 `cgroup.kill` → 等待进程退出（带超时）→ 删除 Socket 目录 → 更新注册表。验收标准：无孤儿进程、无残留 socket、无泄漏 fd。
- 使用 RAII（`Drop`）兜底清理，但 `Drop` 内不得阻塞或 `.await`；需要异步清理时发送到清理 actor。

---

## 4. Rust 规范（Edition 2024 / stable 最新）

- `edition = "2024"`，`rust-version` 写在 `[workspace.package]`；依赖版本集中在 `[workspace.dependencies]`，子 crate 用 `xxx.workspace = true`。
- Lints 集中在 `[workspace.lints]`：`unsafe_code = "forbid"`（确有需要的 crate 单独放开并写 `// SAFETY:`）、`clippy::all`/`clippy::pedantic` warn、`clippy::unwrap_used`/`expect_used` 在非测试代码 deny、`await_holding_lock` deny。
- 错误处理：库 crate 用 `thiserror` 定义具体错误枚举；二进制/边界层可用 `anyhow`，对外（HTTP/MCP）映射为结构化错误，**不泄露宿主路径等敏感信息**。
- 原生 `async fn` in trait / `impl Trait` 返回，不再引入 `async-trait`（除非需要 `dyn`）。使用 `let-else`、`if let` chains（2024）等现代写法。
- 日志：`tracing` + `tracing-subscriber`，关键路径用 `#[tracing::instrument(skip_all, fields(session_id))]`；不得记录 Token、用户输入的密码类内容。
- 新类型包装 ID：`SessionId`、`TabId`、`PaneId`，禁止裸 `String`/`u32` 在模块间传递。
- 输入校验在边界完成（schemars 约束 + 手动 `validate()`），内部代码信任已校验类型。
- 安全：拼接 shell 命令一律使用参数数组（`Command::arg`），**禁止** `sh -c` 拼接用户输入；路径需 canonicalize 并校验在允许根目录之下。
- 测试：单元测试与实现同文件 `#[cfg(test)]`；涉及 bwrap/systemd/zellij 的集成测试用 `#[ignore]` 标记并在 CI 专门环境运行。

## 5. React / 前端规范（React 19 + TypeScript 严格模式）

- 构建：Vite + `pnpm`；`tsconfig` 开启 `strict`、`noUncheckedIndexedAccess`、`exactOptionalPropertyTypes`。
- 仅函数组件 + Hooks；遵循 React 19 规范（`use`、`useActionState`、`useOptimistic` 按需使用；`ref` 作为普通 prop，不再用 `forwardRef`）；兼容 React Compiler（不在渲染期产生副作用、不手动修改 props/state）。
- 服务端状态用 TanStack Query（轮询/缓存/去重），不要手写 `useEffect + fetch` 竞态代码；必须 `useEffect` 时提供清理函数并处理 `AbortController`。
- xterm.js：每个终端页只创建一个 `Terminal` 实例，卸载时 `dispose()` 所有 addon 与 WebSocket；resize 使用 `ResizeObserver` + 节流；断线重连使用指数退避（带上限与抖动），重连后请求全屏重绘。
- 增量渲染同样遵守 §2：WS 输出直接 `terminal.write(chunk)`，**不得**在 React state 中累积终端输出；Dashboard 列表分页/虚拟化，指标轮询间隔 ≥ 1s。
- 样式：Tailwind CSS v4；Lint 使用 `oxlint`（Vite 官方模板默认，含 react / react-hooks / typescript 规则，`--deny-warnings`）；Prettier 格式化。TypeScript 7（原生 `tsc`）。
- 大依赖（xterm.js）按路由 `lazy()` 拆包；组件文件只导出组件（Fast Refresh）。
- Token 不写入 `localStorage` 明文以外的长期位置；WS 鉴权使用 subprotocol 或首帧传递，不放在会被日志记录的 URL query 中（除非服务端已脱敏）。

---

## 6. 产品级硬约束（来自 v0.1 计划）

- MCP **无 `attach` 工具**，所有工具凭 `session_id`（+ `tab_id`/`pane_id`）无状态寻址。
- `snapshot` / `screenshot` **严格只读**，**禁止 `resize` 参数**，不得改变视口、不得抢焦点。
- 插件写入只能用按 `PaneId` 定向的 API（`write_chars_to_pane_id` / `write_to_pane_id`），**严禁移动人类焦点**。
- **锚定客户端（anchor client）**：zellij ≥ 0.46 的插件实例绑定在已连接 client 上；无 client 时后台插件会被卸载，且每次 `zellij pipe --plugin` 都会新建（浮动）实例。因此每个会话必须且只能有 1 个由 Gateway 持有的 PTY `zellij attach` 客户端（`sandbox_runner::AnchorClient`），它同时决定会话视口尺寸，并作为 Web 终端的输出源。禁止为单次请求临时 attach。
- 插件权限通过预写 `~/.cache/zellij/permissions.kdl`（键为插件**裸路径**，非 `file:` URL）授予，不得出现交互式权限弹窗。
- `run_command` 默认 `capture_exit_code: false`。
- 所有 wait 模式必须受 `timeout_ms` 约束，结果在同一响应附带 `SnapshotData` 与 `elapsed_ms`。
- 沙盒内宿主敏感目录（`~/.ssh`、`~/.aws` 等）不可见；默认开启网络（`sandbox_policy.network_enabled: true`），支持手动关闭启用 `--unshare-net`（IP/CIDR 级受控出口规划见 `docs/v0_2/plans/`）。
- v0.1.0 不实现人工审批流程。

## 7. Agent 工作流程

1. 改动前阅读相关 crate 的 `lib.rs`/模块文档与本文件；涉及 Zellij 插件 API 时以 `Cargo.lock` 锁定的 `zellij-tile` 版本源码为准核对签名。
2. 小步提交，每步保证 `fmt` / `clippy -D warnings` / `test` 通过。
3. 新增依赖须加到 `[workspace.dependencies]`，优先选择维护活跃、无 `unsafe` 泛滥的 crate。
4. 遇到 §2 / §3 无法满足的场景，必须在代码中以 `// COMPLEXITY:` 或 `// CONCURRENCY:` 注释说明原因与上界，并在 PR 中标出。

### 7.1 版本号治理规范（PATCH vs MINOR）

- **小更新计划（PATCH + 1）**：每次增量功能、缺陷修复、体验优化等小更新计划完成交付时，统一将版本号 **PATCH 号 +1**（例如 `0.1.4` → `0.1.5`），并同步更新以下权威位置：`Cargo.toml`（`[workspace.package].version`）、`web/package.json`（`version`）、`README.md` 与 `crates/gateway/skills/*/SKILL.md`。
- **大阶段推进（MINOR + 1）**：**禁止**在未经过完整里程碑收尾时擅自升级 MINOR 版本。仅当开发者在一个 MINOR 周期内完成 **review + 去熵**（归档/清理临时方案与冗余文档、归纳该 MINOR 下历次 PATCH 变更）并明确批准进入下一个版本周期时，才可将 **MINOR 号 +1** 且将 PATCH 归零（例如 `0.1.x` → `0.2.0`）。
