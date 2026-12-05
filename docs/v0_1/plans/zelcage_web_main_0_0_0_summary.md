# zelcage-web Blueprint Ivory UI 优化更新摘要

- **补丁文件**：`zelcage-web_main_0.0.0.patch`
- **目标项目**：`zelcage-web`（`web/`，版本 `0.0.0`）
- **应用方式**：
  - 在仓库根目录执行：`git apply zelcage-web_main_0.0.0.patch`（或 `patch -p1 < zelcage-web_main_0.0.0.patch`）
  - 若在 `web/` 目录内执行：`git apply -p2 zelcage-web_main_0.0.0.patch`

## 1. 用户需求（User Requirements）

- 按照 **Blueprint Ivory UI** 设计规范，对 `web-source.tar.gz` 中的 `zelcage-web` 前端页面（Dashboard 与 SessionTerminal）进行全面视觉与工程优化。
- 以 **Warm Ivory（暖象牙纸质感）** 作为默认亮色体验，同时完整支持 **Matte Charcoal（哑光炭黑工程蓝图）** 暗色模式与跟随系统（`Light` / `Dark` / `Auto`）。
- 遵循零布局偏移（Zero-CLS）、渐进式四边线框绘制动效、原生 Web 平台能力（`<dialog>`、`<details>` + `interpolate-size`）、无障碍对比度及强制高对比度兜底规范。
- 严格保持现有功能逻辑与 Playwright E2E 测试（`web/e2e/co_screen.spec.ts`）的 100% 兼容性。

## 2. 设计权衡与关键决策（Discussion & Decisions）

1. **默认主题与双主题切换**
   - 依据“按照 ivory 风格优化”的明确要求，在未保存本地偏好时默认解析为 `light`（Warm Ivory：`#f6f4ee` / `#fbfaf6` 表面、`#1a1916` 炭黑墨色、`#c84b31` 克制陶土红强调、`Newsreader` 衬线标题），并提供 `Light → Dark → Auto` 循环切换与 `matchMedia('(prefers-color-scheme: dark)')` 实时监听。
   - 在 `index.html` 中注入 `<meta name="color-scheme" content="light dark">` 与首屏内联脚本，消除首次渲染闪烁（FOUC），并全部使用 `try / catch` 保护 `localStorage`。
2. **终端与页面配色统一**
   - 原 `SessionTerminal.tsx` 硬编码为 `bg-slate-950` 与圆角大阴影。本次改为跟随主题令牌动态切换，并同步更新 `xterm.js` 的 `term.options.theme`（提供 Ivory 暖纸色与 Charcoal 哑光黑两套高可读 ANSI 配色方案）。
   - 将 `container-type: inline-size` 隔离至专用 `.mc-container` 类（仅用于全宽卡片），避免作用于 `w-fit` 的 `[data-testid="terminal-frame"]` 导致终端紧贴网格宽度塌陷。
3. **E2E 测试与 Zero-CLS 的兼顾**
   - 保留 `e2e/co_screen.spec.ts` 依赖的全部选择器、角色名、`placeholder`、`aria-label`、`data-session-id`、`data-status`/`data-cols`/`data-rows` 及 `data-testid`。
   - `[ ]` 工程括号以 `aria-hidden="true"` 包裹，确保 `getByRole('button', { name: 'Create' | 'Sign in' | 'Destroy' | 'Sign out' })` 精准匹配。
   - `data-testid="ws-status"` 使用 `min-w-[11ch]` 固定宽度而非隐藏节点堆叠，确保零抖动且满足 `toHaveText('open')`。
   - `Destroy` 按钮保持直接触发删除，不额外插入阻塞式确认弹窗，避免破坏现有 E2E 流程；改为通过顶部 `[ ⌘K ]` / `Ctrl+K` 提供非阻塞式原生 `<dialog>` 命令面板（快速跳转分区、直达活动会话终端或切换外观）。

## 3. 最终实现明细（Final Implementation）

| 文件 | 变更类型 | 核心内容 |
| :--- | :--- | :--- |
| `web/index.html` | 修改 | 添加 `color-scheme` 元标签、Google Fonts（`Inter`、`Newsreader`、`JetBrains Mono`）预连接与防 FOUC 内联主题初始化脚本。 |
| `web/src/lib/theme.ts` | 新增 | 实现基于 `useSyncExternalStore` 的双主题状态管理（`light` / `dark` / `system`）、`matchMedia` 变更监听以及 `XTERM_THEMES` 双主题终端配色。 |
| `web/src/index.css` | 修改 | 构建完整 Blueprint Ivory 设计令牌体系、四边顺序线框绘制动效（`~1.15s`，仅合成层属性，受 `prefers-reduced-motion` 保护）、纯 CSS `-45deg` 斜线分隔带、`StableLabel` 零偏移网格、`scrollbar-gutter: stable`、`<details>` `interpolate-size` 过渡、`<dialog>` 顶层样式、宽屏左侧标尺导航及 `@media (forced-colors: active)` 兜底。 |
| `web/src/components/BlueprintPrimitives.tsx` | 新增 | 封装 `FrameReveal`、`HatchDivider`、`StableLabel`、`ThemeToggle`、`SectionRuler`（`>= 1280px` 悬停与 `:focus-visible` 同步展开）及原生 `<dialog>` `CommandDialog`（含 `closedby="any"` 与 IME 安全回车处理）。 |
| `web/src/pages/Dashboard.tsx` | 修改 | 重构登录页与主控制台：单行紧凑粘性顶栏、`FRAME 00` 实时遥测摘要条（`tabular-nums`）、`FRAME 01` 创建会话表单（含 `:user-invalid` 校验与原生 `<details open>` 沙箱资源限制折叠区）、`FRAME 02` 活动会话毛细线表格（图标+文字双重语义状态标签与括号按钮）及 `SectionRuler`。 |
| `web/src/pages/SessionTerminal.tsx` | 修改 | 全面切换为 Blueprint Ivory 双主题令牌与同步 xterm 配色、四角 L 形准星终端外框、零抖动连接状态与尺寸预设工具栏，并集成 `ThemeToggle`。 |
| `web/src/pages/LazySessionTerminal.tsx` | 修改 | 将懒加载 Suspense 占位视图统一为 Ivory 风格四角准星线框。 |

## 4. 验证状态（Verification）

- **补丁完整性**：已通过 `git apply --check` 与实际 `git apply` 在原始解压目录副本上验证，7 个文件（5 改 2 增）无冲突干净应用。
- **构建与测试说明**：当前沙盒环境未预装 `pnpm` 与项目 `node_modules`（压缩包未包含依赖），因此未在沙盒内执行 `pnpm typecheck` / `pnpm lint` / `pnpm build` / `pnpm test:e2e`。代码编写已严格按 `tsconfig.app.json`（含 `strict`、`exactOptionalPropertyTypes`、`verbatimModuleSyntax`、`noUncheckedIndexedAccess`）、`.oxlintrc.json`（`react/only-export-components`）及 `.prettierrc.json` 规范核对；应用补丁后建议在本地执行 `pnpm typecheck && pnpm lint && pnpm build` 验证。
