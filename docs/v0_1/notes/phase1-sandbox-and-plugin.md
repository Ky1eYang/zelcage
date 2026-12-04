# v0.1 Phase 1 实施记录：沙盒与插件

状态：✅ 已完成并通过端到端冒烟（`cargo run -p sandbox-runner --example smoke -- /tmp/zc-ws`）。

## 进程模型

```text
gateway ─spawn→ systemd-run --user --scope (MemoryMax/CPUQuota/TasksMax, MemorySwapMax=0)
                 └─exec→ bwrap (--unshare-pid/ipc/uts/cgroup, 默认 --unshare-net, --die-with-parent, --clearenv)
                          └─ zelcage-sandbox-init (PR_SET_CHILD_SUBREAPER + Landlock FullyEnforced)
                               └─ zellij attach --create-background <session_id>
                                    └─ zellij server（守护化后 re-parent 到 init）
gateway ─PTY→ zellij attach <session_id>   (AnchorClient：常驻唯一 client)
gateway ─CLI→ zellij pipe --plugin zelcage-bridge   (拓扑 / 无焦点写入 / 只读回滚)
```

* init 通过 `wait()` 阻塞回收所有后代，**无轮询**；zellij server 退出 → init 退出 → bwrap 退出 → scope 回收。
* 销毁：`cgroup.kill`（失败回退 `systemctl --user kill -s SIGKILL`）→ 带超时等待 → 删除 socket/home 目录；幂等。
* Gateway 崩溃：`kill_on_drop` + `--die-with-parent` 保证无孤儿进程（残留目录由启动对账清理，Phase 3）。

## 文件系统视图

* 只读：`/usr`（及 merged-usr 符号链接）、`/etc` 白名单、`/opt/zelcage/{bin,plugins}`。
* 读写：workspace（同路径）、socket 目录（同路径，便于宿主 CLI 访问）、`/home/zelcage`（每会话独立 host 目录）、tmpfs `/tmp`。
* `/home` 为 tmpfs → `~/.ssh`、`~/.aws` 等不可见（冒烟输出：`ls: cannot access '/home/zelcage/.ssh'`）。
* workspace 必须 canonicalize 后位于允许根之下、不能等于根本身、不能与敏感目录重叠。

## 关键发现（zellij 0.46.1）

1. **会话索引**：0.46 用 `~/.cache/zellij/.../session_index-*.sqlite` 把会话名映射到 socket id。宿主侧 CLI 必须使用与沙盒相同的 `HOME`/`XDG_CACHE_HOME`（即会话 home 目录），否则报 “Session not found”。
2. **插件权限缓存键**是 `RunPluginLocation::to_string()`，对 `file:` 插件为**裸路径**（`/opt/zelcage/plugins/zellij-bridge-plugin.wasm`）。
3. **插件绑定 client**：`WasmBridge::remove_client` 会清理该 client 的插件实例。纯 headless 会话（0 client）下后台插件不可达，`zellij pipe --plugin` 每次都会新建浮动实例（资源泄漏 + 干扰人类视图）。解决：每会话 1 个常驻 `AnchorClient`（PTY），它也负责把视口固定为 `initial_cols × initial_rows`，并作为 Web 终端输出源（broadcast 环形缓冲，容量 256 块；慢消费者 `Lagged` → 全屏重绘）。
4. 只读读取：插件 `get_pane_scrollback`（需 `ReadPaneContents`）已可用；CLI 兜底 `zellij action dump-screen --pane-id`，同样不移动焦点。`zellij subscribe --pane-id` 可作为 Wait 引擎的事件源（Phase 2）。

## 复杂度 / 并发说明

| 结构 / 操作 | 复杂度 |
| --- | --- |
| 插件拓扑缓存 `BTreeMap<TabId,_>` + `HashMap<PaneId,TabId>` | 定位 O(1)/O(log P)；应用 zellij 全量 manifest O(T+P)（zellij 推送即全量，`COMPLEXITY` 注释已标注） |
| 插件权限前挂起队列 | 上限 64，超出立即拒绝 |
| `ZellijCtl` 每次调用 | 全局 FIFO `Semaphore`（默认 32）+ 超时 + stdout 上限 8 MiB，`kill_on_drop` |
| AnchorClient | 每会话 2 个线程 + 有界 broadcast(256) + 有界 mpsc(64)；输入满时丢弃而非阻塞 |
| Gateway 注册表 | `BTreeMap`（UUIDv7 有序）→ 查找 O(log N)，keyset 分页 O(log N + n) |
| Wait 引擎 | `IdleTracker`（代数 + 时间戳）O(1)；`IncrementalMatcher` 仅匹配新行 + k 行重叠窗口，部分行上限 8 KiB |

## 后续（Phase 2–4）

* Phase 2：`term-render` 光栅化（cosmic-text + tiny-skia）；基于 `subscribe`/anchor 流驱动 Wait 引擎。
* Phase 3：会话 actor、SQLite（sqlx）、rmcp `/mcp`、WS ↔ AnchorClient 桥、OAuth2、启动对账清理残留目录。
* Phase 4：前端联调（骨架已就绪：Dashboard 分页轮询、xterm 终端页含重连/resize 节流）。
