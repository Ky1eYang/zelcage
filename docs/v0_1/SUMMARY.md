# zelcage v0.1.x Summary (v0.1.0 – v0.1.5)

本文件归纳 `v0.1.x` MINOR 周期的演进历程、已验证基线与向 `v0.2.0` 结转的演进事项。

## 1. 版本演进脉络

| 版本 | 核心交付 |
| --- | --- |
| **v0.1.0** | 完成 Linux 沙盒隔离（`systemd-run --user --scope` Cgroup v2 + `bwrap` + Landlock LSM）、`zellij-bridge-plugin`（`wasm32-wasip1` 无焦点定向写入）、`term-render`（ANSI → PNG/WebP + 纯文本预览）、Gateway（SQLite keyset 分页、`axum` WebSocket PTY 桥接、统一 Wait 引擎）与 React + `xterm.js` 前端。 |
| **v0.1.3** | 引入 Blueprint Ivory 双主题界面与 `⌘K` 命令面板；服务端实现 SEP-2640 Skills over MCP（`skills/list` / `skills/get`）、MCP Resources（`skill://...`）与 MCP Prompts（`zelcage-guide`、`zelcage-session-workflow`、`zelcage-debug-pane`）。 |
| **v0.1.4** | 实现外层 PTY 原生 asciicast v2（`.cast`）录制（固定缓冲、防抖缩放滤波、单文件字节上限）、Web 端 `asciinema-player` v3 固定最大画布回放，以及流式 `agg` GIF 导出（含残影清屏选项）。 |
| **v0.1.5** | 对齐 `drafting-ui` 规范（统一明暗模式 `Inter` + `JetBrains Mono` 字体、1px 直角 `Checkbox`/分段控件）；支持客户端上传并离线重播本地 `.cast`（v2/v3）；将 `network_enabled` 默认策略调整为 `true`（支持手动关闭启用 `--unshare-net`）；新增基于 `cmd.sock`（非阻塞 `SOCK_DGRAM`）与沙盒 `.bashrc`/`.zshrc` hook 的人类命令采集与 `4096` 字节 MCP Marker（含 O(1) 去重，不录键盘输入）；重构 Replay 页面为最大可视外框中心锚定 + 右侧可折叠手风琴 `Operations` 时间轴（压缩时间对齐跳转与命令详情审视）；在 `AGENTS.md §7.1` 确立 PATCH/MINOR 版本治理规范。 |

## 2. 去熵与文档归档

- 已移除过时前端补丁归档 [zelcage-web_main_0.0.0.patch](file:///home/kyle/项目/zelcage/docs/v0_1/plans/zelcage-web_main_0.0.0.patch)（其内容已完整合入代码主线）。
- 保留各阶段计划与验收文档供溯源：[acceptance.md](file:///home/kyle/项目/zelcage/docs/v0_1/acceptance.md)、[replay_ux_and_default_network.md](file:///home/kyle/项目/zelcage/docs/v0_1/plans/replay_ux_and_default_network.md)。

## 3. 结转至 `v0.2.0` 的待办规划

以下高阶能力在 `v0.1.x` 完成边界对齐并归档于 `docs/v0_2/plans/`，将在 `v0.2.0` 周期依次推进：

1. **MCP Description 分层解耦与旧客户端兼容**：[mcp_schema_and_description_ergonomics.md](file:///home/kyle/项目/zelcage/docs/v0_2/plans/mcp_schema_and_description_ergonomics.md)
2. **受控出口网络隔离（本地入口 + 公网出口，屏蔽私网 CIDR）**：[restricted_egress_networking.md](file:///home/kyle/项目/zelcage/docs/v0_2/plans/restricted_egress_networking.md)
3. **终端多编码前置转码（`encoding_rs` PTY 垫片与热切换）**：[terminal_encoding_transcoder.md](file:///home/kyle/项目/zelcage/docs/v0_2/plans/terminal_encoding_transcoder.md)
