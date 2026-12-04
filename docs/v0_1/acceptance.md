`zelcage` v0.1 的交付验收建议采用“四层测试金字塔 + 阶段门禁（Milestone Gates）”**策略：在常规功能测试之外，把验收重心放在**沙盒防越权、无焦点/视口干扰、Wait 超时兜底、进程树彻底清理这四个最容易在真实 Linux 环境下出隐蔽 Bug 的核心不变量上。

---

## 一、交付验收阶段门禁（Milestone Gates）

将验收拆解为 4 个阶段，前一阶段门禁未通过不进入下一阶段联调：

1. **Gate 1（沙盒与插件层）**：`sandbox-runner` 能在特定非 root Linux 用户下无头拉起受限 Zellij Server；`zellij-bridge-plugin` 自动加载，通过 `zellij pipe` 完成拓扑读取与定向写入。
2. **Gate 2（渲染与等待层）**：`term-render` 可无浏览器将 ANSI 流渲染为 PNG/WebP 及纯文本预览；`WaitConfig` 的 4 种模式及 `timeout_ms` 硬上限在单元测试中全部通过。
3. **Gate 3（Gateway 与 MCP 协议层）**：`axum` + `rmcp`（Streamable HTTP）跑通全量 9 个 MCP 工具；Bearer Token 与可选 OAuth2 鉴权生效；多 Session 并发互不干扰。
4. **Gate 4（人机共屏与最终交付）**：React Dashboard 准确展示 cgroup 资源占用；Web 端 `xterm.js` 与外部 MCP Agent 并发操作同一 Session 时，无焦点抢占、无视口跳动、`close_session` 无孤儿进程残留。

---

## 二、测试用例的工程配置方式

由于涉及真实的 Linux Namespace、Cgroup v2 和 `bwrap`，建议将测试按“无特权纯逻辑测试”**与**“Linux 宿主环境集成测试”分离配置，避免在普通开发机或受限 CI 中直接报错：

```text
zelcage/
├── crates/
│   ├── term-render/tests/          # 纯 Rust 单元测试（ANSI 样例 -> PNG/文本快照比对）
│   ├── gateway/tests/
│   │   ├── unit_wait_engine.rs     # Mock Pane 输出流，测试 idle/regex/timeout 边界
│   │   ├── unit_auth.rs            # Bearer Token & OAuth2 JWT 校验测试
│   │   └── integration_mcp.rs      # 标记 #[ignore]，需在 Linux 沙盒环境运行
│   └── sandbox-runner/tests/
│       └── linux_sandbox_e2e.rs    # 标记 #[ignore]，验证 bwrap/cgroup/Landlock 真实隔离
└── web/
    └── e2e/                        # Playwright 测试：Dashboard + xterm.js + MCP 并发共屏

```

* **Cargo 测试分层运行**：
* 日常开发 / PR 检查：`cargo test --workspace`（只跑纯逻辑、Schema 校验、Mock 等待器与渲染单测，秒级完成）。
* Linux 验收环境全量测试：`cargo test --workspace -- --ignored --test-threads=1`（真实拉起 `systemd-run --user` + `bwrap` + Zellij，避免并发抢占环境资源）。


* **验收环境前置校验脚本（Pre-flight Check）**：在跑集成测试前，先由脚本检查宿主机是否满足条件（内核支持 Cgroup v2 与 Landlock、`unshare -Ur` 可用、`bwrap` 与 `zellij` 版本达标、`XDG_RUNTIME_DIR` 存在）。

---

## 三、核心测试用例与验收标准矩阵

### 1. 沙盒隔离与资源生命周期（安全底线）

| 测试项 | 测试用例配置（操作） | 验收标准（Pass Criteria） |
| --- | --- | --- |
| **文件系统隔离** | 在沙盒内执行 `ls ~/.ssh`、读写 `workspace` 外的宿主机临时文件、向 `/usr` 写入 | 宿主机敏感目录不可见或返回 `Permission denied`；仅 `workspace` 可读写 |
| **网络隔离** | `network_enabled: false` 创建会话，在 Pane 内执行 `curl`/`ping` 外网或访问宿主机 `127.0.0.1` 端口 | 网络请求直接失败（无路由/不可达），无法触达宿主机 Gateway 端口 |
| **跨会话物理隔离** | 同时创建 Session A 与 B，在 A 的终端内执行 `zellij ls` 或尝试访问 B 的 Socket | A 中仅能看到自身会话，无法发现或操控 B |
| **Cgroup 资源上限** | 创建 `memory_max_mb: 256`、`tasks_max: 32` 的会话，分别在 Pane 内触发内存分配超限与 Fork 炸弹 | 仅触发沙盒内进程被 OOM Killer 终止或 `fork` 报错，宿主机与 Gateway 保持正常响应 |
| **彻底销毁无残留** | 在会话内启动后台守护进程（如 `nohup sleep 3600 &`），随后调用 `close_session` | `close_session` 返回成功；宿主机 `ps` 查无该会话对应的 Zellij 及 `sleep` 进程；专属 Socket 目录已清理 |

### 2. MCP 工具集、等待引擎与无焦点干扰

| 测试项 | 测试用例配置（操作） | 验收标准（Pass Criteria） |
| --- | --- | --- |
| **无焦点定向写入** | 创建含 2 个 Pane（P1、P2）的会话；Web 端人类聚焦在 P1，MCP 持续向 P2 调用 `send_input` / `run_command` | P2 正常收到输入并执行；Web 端焦点始终停留在 P1，不发生切换 |
| **视口只读保护** | Web 端以任意窗口尺寸连接会话，MCP 连续调用 `snapshot` 与 `screenshot` | 观测工具正常返回内容；Web 端 `xterm.js` 的行列数与排版不发生任何跳动 |
| **输入模式区分** | 用 `send_input` 发送 `text: "abc"`（不带 Enter）与 `keys: ["Ctrl+c"]`；用 `run_command` 发送 `echo hi` | `send_input` 不自动换行且能正确中断前台进程；`run_command` 自动执行且默认不向终端注入退出码噪点 |
| **Wait 模式与硬超时** | 分别测试 `fixed_ms`、`idle`（慢速输出后静默）、`regex`（匹配特定提示符）及永不结束的 `sleep 60` + `timeout_ms: 2000` | 前三者按预期触发对应 `wait_status` 并附带最新快照；超时用例在 ~2000ms 内强制返回 `status: timeout`，不阻塞 |
| **轻量渲染输出** | 在 Pane 内运行带 ANSI 色彩的表格或 TUI，调用 `screenshot(format="png", include_text_preview=true)` | 返回合法 PNG Base64（可解码且尺寸非空），同时返回可读的 `text_preview`；单次渲染耗时通常在百毫秒内 |

### 3. 鉴权、Dashboard 与人机共屏

| 测试项 | 测试用例配置（操作） | 验收标准（Pass Criteria） |
| --- | --- | --- |
| **Bearer Token 鉴权** | 不带 Token 或带错误 Token 访问 Dashboard API、WS、`/mcp` | 统一返回 `401 Unauthorized`；携带正确 Token 正常放行 |
| **MCP OAuth2 配置** | 开启 OAuth2 模式，请求 `/.well-known/oauth-protected-resource` 并使用有效/过期 JWT 调用 `/mcp` | 元数据端点返回符合 MCP 规范的 JSON；过期/无效 JWT 被拒绝，有效 JWT 正常调用工具 |
| **Dashboard 监控** | 创建多个会话并在其中一个运行高 CPU/内存任务，观察 React Dashboard | 列表实时反映会话状态，cgroup 内存/CPU 读数随负载变化，点击销毁按钮可同步清理后端 |
| **人机协同接管** | MCP 执行交互式脚本停在 `Continue? [y/n]`，人类在 Web 端敲击 `y` + 回车，随后 MCP 调用 `wait_for` | 人类输入立即生效，MCP 侧通过 `wait_for` / `snapshot` 捕获到后续输出，双向状态完全同步 |

---

这套验收方案将 `zelcage` v0.1 的验证收拢为“日常无依赖单测 + Linux 真实沙盒集成测试 + Playwright 共屏测试”三套可执行资产，既保证了开发期的高频快速反馈，又在交付前用明确的 Pass Criteria 兜住了沙盒隔离、资源清理和人机共屏这三个最关键的风险点。
