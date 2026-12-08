# PLAN: Replay 体验增强、人机命令时间轴与默认网络策略（v0.1.x）

> 本计划基于 `/goal-to-spec-aligner` 流程对齐确认，拆分为 5 个可独立验证的实施阶段（Phase 1 – Phase 5）。所有 Rust / Web 变更严格遵守仓库根目录 [AGENTS.md](file:///home/kyle/项目/zelcage/AGENTS.md) 的复杂度（O(1) 增量 / 有界缓冲）与异步并发红线。

---

## 1. 目标与核心边界（Target）

1. **Replay 紧贴边框（1A）**：消除 `SessionReplay` 播放框下方大块黑底留白，使 `1px` 边框与四角准星（`mc-corner`）在任意录屏宽高比下均紧贴 `asciinema-player` 实际渲染区域，并随右侧 Sidebar 展开/折叠自适应缩放。
2. **Replay 右侧可折叠操作点 Sidebar（2B + 详情审视）**：
   - 统一展示 **MCP 动作**（`run_command` / `send_input` / `action`）与 **人类交互提交的 Shell 命令**（`.cast` `"m"` 事件），同时兼容外部上传 `.cast` 自带的 `"m"` markers。
   - **安全红线**：仅记录“已触发执行的事件与明文命令”，**绝不记录原始键盘按键流（`"i"`）或交互式密码输入（如 `read -s` / `sudo`）**。
   - 每条记录默认展示单行截断摘要，提供无边框图标按钮（`.mc-icon-btn`）点击展开/审视完整命令详情；点击条目调用 `player.seek(...)` 快速跳转并同步高亮当前播放进度。
3. **默认开启 Network，支持手动关闭**：
   - `SandboxPolicy.network_enabled` 默认值改为 `true`（Dashboard 默认勾选，取消勾选即手动开启 `--unshare-net` 断网隔离），同步更新协议、Prompt/Skill 文档与单测。
   - IP/CIDR 级出口白名单隔离（只通本地指定入口 + 公网、屏蔽局域网内网）纳入下一 MINOR 版本（见 [docs/v0_2/plans/restricted_egress_networking.md](file:///home/kyle/项目/zelcage/docs/v0_2/plans/restricted_egress_networking.md)）。

---

## 2. 分阶段实施计划（Phased PLAN）

### Phase 1：默认网络策略切换（Protocol + UI + Docs）

- **目标文件**：
  - [crates/protocol/src/sandbox.rs](file:///home/kyle/项目/zelcage/crates/protocol/src/sandbox.rs)
  - [crates/protocol/src/tools.rs](file:///home/kyle/项目/zelcage/crates/protocol/src/tools.rs)
  - [crates/gateway/src/prompts.rs](file:///home/kyle/项目/zelcage/crates/gateway/src/prompts.rs)
  - [crates/gateway/skills/zelcage-sandbox/SKILL.md](file:///home/kyle/项目/zelcage/crates/gateway/skills/zelcage-sandbox/SKILL.md)、[crates/gateway/skills/zelcage-troubleshooting/SKILL.md](file:///home/kyle/项目/zelcage/crates/gateway/skills/zelcage-troubleshooting/SKILL.md)
  - [web/src/pages/Dashboard.tsx](file:///home/kyle/项目/zelcage/web/src/pages/Dashboard.tsx)
  - [AGENTS.md](file:///home/kyle/项目/zelcage/AGENTS.md)
- **具体 SPEC**：
  - `SandboxPolicy` 新增 `const fn d_network() -> bool { true }`，为 `network_enabled` 添加 `#[serde(default = "d_network")]`，`SandboxPolicy::default().network_enabled = true`。
  - `Dashboard.tsx` 中 `Create Session` 表单的 `Enable network` `<Checkbox>` 添加 `defaultChecked`；取消勾选提交 `network_enabled: false`（由 `sandbox-runner/src/spec.rs` 注入 `--unshare-net`）。
  - 同步更新 `AGENTS.md §6`、MCP Prompt 默认参数说明（`"true"`）及嵌入式 Skill 文档。
- **验证方法**：
  - `cargo test -p protocol -p gateway`：验证缺省反序列化 `network_enabled == true`，显式传 `false` 时保留 `false` 且生成 `--unshare-net`。

---

### Phase 2：提升 `.cast` Marker 容量与 MCP 完整命令记录

- **目标文件**：
  - [crates/sandbox-runner/src/recorder.rs](file:///home/kyle/项目/zelcage/crates/sandbox-runner/src/recorder.rs)
  - [crates/gateway/src/session.rs](file:///home/kyle/项目/zelcage/crates/gateway/src/session.rs)
- **具体 SPEC**：
  - 将 `recorder.rs` 中 `MAX_MARKER_LEN` 从 `160` 提升至 `4096` 字节（O(1) 固定上界，单行远低于 `MAX_CAST_LINE_BYTES = 1 MiB`），继续通过 `sanitize_marker` 清理控制字符与换行以保持 NDJSON 合法性。
  - 在 `session.rs` 中增强写入 `"m"` Marker 的标签格式（兼容人类 Shell 标记与前端统一解析）：
    - `run_command`：`[mcp:run_command p{pane_id}] {cmd}`
    - `send_input`：`[mcp:send_input p{pane_id}] {sanitized_text_or_keys}`
    - `action`：`[mcp:action:{op} p{pane_id}]` / `[mcp:action:{op} t{tab_id}]`
- **验证方法**：
  - `cargo test -p sandbox-runner -p gateway`：验证超长命令（> 4096B）被安全截断且 UTF-8 边界完整、不破坏 `.cast` NDJSON 格式。

---

### Phase 3：沙盒人类 Shell 命令采集通道（非阻塞、无键盘流）

- **目标文件**：
  - [crates/sandbox-runner/src/bin/zelcage-sandbox-init.rs](file:///home/kyle/项目/zelcage/crates/sandbox-runner/src/bin/zelcage-sandbox-init.rs)
  - [crates/sandbox-runner/src/files.rs](file:///home/kyle/项目/zelcage/crates/sandbox-runner/src/files.rs)
  - [crates/sandbox-runner/src/paths.rs](file:///home/kyle/项目/zelcage/crates/sandbox-runner/src/paths.rs)
  - [crates/sandbox-runner/src/anchor.rs](file:///home/kyle/项目/zelcage/crates/sandbox-runner/src/anchor.rs)
  - [crates/sandbox-runner/src/runner.rs](file:///home/kyle/项目/zelcage/crates/sandbox-runner/src/runner.rs)
- **具体 SPEC**：
  - **IPC 通道**：在 `paths.socket_dir`（已读写 bind-mount 入沙盒）分配 `cmd.sock`（Unix `SOCK_DGRAM`）。
  - **沙盒内上报工具**：在 `zelcage-sandbox-init` 增加子命令 `emit-cmd --socket <path> <cmd>`（直接非阻塞 `send_to` 发送 ≤ 4096B 数据报，失败即静默返回，永不阻塞用户 Shell）。
  - **Shell Hook**：在 `files.rs` 生成 `$SANDBOX_HOME/.bashrc`（及 `.bash_profile` / `.zshrc` 兼容配置）：
    - `bash` 使用 `PROMPT_COMMAND` 置位 + `trap '...' DEBUG`（仅在交互式顶层命令执行前触发一次即复位，不进入子 Shell，不捕获 `read -s` / TUI 按键）。
    - `zsh` 使用 `preexec()` 接收 `$1` 原始命令行。
    - Hook 通过 `/opt/zelcage/bin/zelcage-sandbox-init emit-cmd` 上报命令，跳过空行与 hook 自身。
  - **宿主机接收与 O(1) 去重**：
    - `runner.rs` / `anchor.rs` 为每个开启录制的会话派生 1 个受 `CancellationToken` / `TaskTracker` 管理的轻量监听任务读取 `cmd.sock`，收到后调用 `AnchorClient::record_marker("[shell] {cmd}")`。
    - **O(1) 去重**：`AnchorClient` 仅保存最近 1 条 MCP 写入命令与时间戳；若 500ms 内 `cmd.sock` 收到相同命令文本（由 MCP `run_command` 注入换行触发），自动跳过以避免时间轴出现重复条目。
    - 会话销毁或 `Drop` 时清理 `cmd.sock`，确保无残留任务与文件描述符。
- **验证方法 & 检查点**：
  - 单元测试 + 沙盒集成测试：1) 人类输入命令生成 `[shell] ...` marker；2) `read -s` 密码输入或未按回车的按键不产生任何事件；3) 关闭会话后 `cmd.sock` 被清理且无孤儿任务。
  - **★ 检查点 1**：启动真实会话测试人机交互命令录制效果，确认无误捕获或重复条目后再推进至视觉精调。

---

### Phase 4：Replay 边框紧贴（1A）+ 右侧可折叠操作点 Sidebar（前端）

- **目标文件**：
  - [web/src/lib/localCast.ts](file:///home/kyle/项目/zelcage/web/src/lib/localCast.ts)
  - [web/src/index.css](file:///home/kyle/项目/zelcage/web/src/index.css)
  - [web/src/pages/SessionReplay.tsx](file:///home/kyle/项目/zelcage/web/src/pages/SessionReplay.tsx)
- **具体 SPEC**：
  - **Marker 解析（`localCast.ts`）**：
    - 在 `parseLocalCast` 的单遍线性扫描中同步提取 `markers: CastMarker[]`（每条包含 `index`, `timeSec`, `source: 'mcp' | 'shell' | 'marker'`, `tag`, `summary`, `detail`），兼容 `v2`（绝对秒）与 `v3`（累加时间差），以及外部 `.cast` 的任意 `"m"` 字符串标签。
    - 同时供网关录制的 `remoteCastText` 与本地上传 `.cast` 复用。
  - **紧贴边框布局（1A）**：
    - 覆盖非全屏下 `.ap-wrapper { height: auto; }`（保留 `.ap-wrapper:fullscreen { height: 100%; }`），将外层 `.mc-frame` 设为 `w-fit h-fit max-w-full max-h-full`，消除下方留白，使 4 条 `1px` 边线与四角准星紧贴播放器画面。
  - **右侧可折叠 Sidebar（遵循 `drafting-ui`）**：
    - 主区采用双栏 flex 布局：左侧播放舞台（`min-w-0 flex-1`），右侧 Sidebar（默认桌面端展开、窄屏可折叠，提供顶栏 `[ Operations (N) ]` 开关按钮）。
    - Sidebar 使用 `1px solid var(--border)` 左侧分割线与 `.mc-scroll-pane`（无嵌套四边边框），顶部带来源筛选或数量统计（`tabular-nums`）。
    - 每条操作点展示：`#序号` + `mm:ss` 时间戳 + 来源标识（`MCP` / `SHELL` / `MARK`）+ **单行截断命令摘要** + 无边框详情图标按钮（`.mc-icon-btn`，`aria-label="Inspect command details"`）。
    - 点击条目调用 `player.seek(marker.timeSec)` 跳转；通过低频时间同步高亮当前播放时间所在操作点；点击详情按钮可展开/切换查看完整 `detail` 命令文本（支持一键复制）。
- **验证方法 & 检查点**：
  - `cd web && pnpm format && pnpm lint && pnpm typecheck && pnpm build` 零警告通过。
  - **★ 检查点 2**：浏览器实测宽屏录屏（如 `232×54`）与本地上传 `.cast`，核对底边无多余空白、Sidebar 折叠自适应及详情审视交互。

---

### Phase 5：全量编译检查与服务重启

- **执行命令**：
  - `cargo fmt --all --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo clippy -p zellij-bridge-plugin --target wasm32-wasip1 -- -D warnings`
  - `cargo test --workspace`
  - `cargo build -p zellij-bridge-plugin --target wasm32-wasip1 --profile release-wasm`
  - `cargo build --release -p sandbox-runner --bin zelcage-sandbox-init -p gateway --bin zelcage-gateway`
  - `cd web && pnpm lint && pnpm typecheck && pnpm build`
- **重启服务**：
  - 重启 `zelcage-gateway.service`（`--listen 0.0.0.0:7681 --web-dir web/dist`），验证 `/healthz` 与 `/api/info`。
