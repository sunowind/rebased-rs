# Rebased-rs UI / 交互优化执行计划（UI Optimization Plan）

> 本计划承接 [docs/UI_HANDOVER.md](file:///Users/jianxiao/Project/personal/projects/rebased-rs/docs/UI_HANDOVER.md)，基于 `ui-verify` 与 `web-design-guidelines`（保留 IntelliJ New UI 高密度桌面美学）的全量静态审查结果编制，面向后续新开会话或 `/pi-worker` 按 Wave 直接落地执行，无需重复全仓调研。

---

## 1. 文档定位与基线状态

### 1.1 静态门禁基线（已实测通过）
- `pnpm --dir web typecheck`：通过
- `pnpm --dir web build`（含 `rebased-merge-wasm`）：通过
- `node scripts/l10n-check.mjs`：`zh-cn: 726 strings, 0 missing, 636 unused`（通过）
- 安全红线扫描（`web/src` 下 `innerHTML` / `outerHTML` / `dangerouslySetInnerHTML` / `document.write` / `eval(` / `new Function`）：0 命中
- **待执行阶段补齐项**：当前环境 PATH 尚未安装 `playwright-cli` 与 `tauri-pilot`（已检测到本机存在 Chromium 缓存），因此第二关无头浏览器（`1024x680` & `1280x800` × Light & Dark）截图核验与第三关真机 `WKWebView` 复验需在各 Wave 执行阶段按第 9 节验收闭环补齐。

### 1.2 全局红线与设计约束
1. **禁止手改** `web/src/types/generated.ts`（需变更 Rust DTO 时再跑 `bash scripts/gen-types.sh`）。
2. **安全红线**：`web/src/**` 严禁引入 `innerHTML`、`outerHTML`、`dangerouslySetInnerHTML`、`document.write`、`eval`、`new Function`。
3. **本地化门禁**：所有新增 UI 文案必须使用字面量 `t('...')`（禁止模板字符串），并同步更新 `web/l10n/bundle.l10n.zh-cn.json`；改动后必跑 `node scripts/l10n-check.mjs`。
4. **桌面高密度美学**：保留 IntelliJ New UI / macOS 原生工具的高信息密度与紧凑间距，不套用营销网页式大留白。

---

## 2. 全局协作与 `/pi-worker` 分工规范

### 2.1 角色分工原则
- **主脑（高推理模型）负责**：
  - **Wave 1**（全站公共 CSS/基础组件底座 + Rust 宿主窗口协调，跨边界影响面最大）
  - **Wave 5** 中 `web/src/merge/**` 核心同步滚动、SVG 连接带与确认框安全逻辑
  - **Wave 6** 布局记忆、全量收尾与独立复审（含截图与真机核验）
- **`/pi-worker`（后台 `pi` + `df-dev`）负责**：
  - 边界清晰、独占目录的 **Wave 2**（`web/src/shell/**`）、**Wave 3**（`web/src/commit/**`）、**Wave 4**（`web/src/log/**`，主脑先定 store 接口切片后执行）以及 **Wave 5 Diff 侧**（`web/src/diff/**`）。

### 2.2 并行隔离与派工硬约束
- 多路并行修改同一仓库时，**必须**为每个写入型 `/pi-worker` 分配独立 `git worktree` 与**严格独占文件所有权**，禁止两个 `pi` 同时修改或编译同一工作目录。
- 派发给 `pi` 的首个 prompt 必须包含以下硬约束：
  1. 严格限制只修改分配的独占文件清单，禁止越界修改其他目录或公共文件。
  2. 禁止 `git commit` / `git push`，禁止启动子 agent。
  3. 禁止在 bash 中执行 `rm -rf`、`git checkout --`、`git reset --hard` 或手工创建 `/tmp` 探针仓（测试一律写在原生测试框架与临时目录 API 中）。
  4. 改完后跑通对应验证命令（`pnpm --dir web typecheck`、`pnpm --dir web build`、`node scripts/l10n-check.mjs` 及安全扫描）。
  5. 将改动摘要（含修改的 `path:line` 与实测输出）写入指定的 scratch 总结文件，完成或阻塞时通过 `hc send $HC_TERMINAL_ID "<状态与总结路径>"` 回报。
- 每个 `pi` 回报完成后，主脑必须亲自核查 `git status` / `git diff` 并复跑全量门禁；中大型或跨边界改动由主脑拉起独立 `df-review` 子代理评审至 `APPROVED`。

---

## 3. Wave 1 (P0) — 主题无闪烁、对比度修复与公共基础组件 Bug 清零

- **执行者**：主脑（跨 Rust 宿主 + 全站共享底座）
- **独占文件**：
  - `web/index.html`, `web/diff.html`, `web/merge.html`
  - `web/src/lib/base.css`, `web/src/lib/theme.ts`, `web/src/lib/icons.tsx`, `web/src/lib/menu.tsx`, `web/src/lib/components.tsx`, `web/src/lib/shortcutText.ts`
  - `src-tauri/src/windows.rs`, `src-tauri/src/handlers/app.rs`, `src-tauri/tauri.conf.json`

### 具体改造项
1. **消除启动与切主题白屏闪屏**
   - `web/index.html`、`web/diff.html`、`web/merge.html`：在 `<head>` 增加 `<meta name="theme-color">` 与内联首屏 `<style>`，基于 `@media (prefers-color-scheme: dark)` 预设 `html, body` 背景（Dark `#2b2d30` / Light `#f7f8fa`），消除 WebView 首帧白屏。
   - `web/src/lib/base.css` 与 `web/src/lib/theme.ts`：将 `color-scheme: dark | light` 同步挂到 `document.documentElement`（`html` 根元素，而不仅在 `body.ij-*` 上），使原生滚动条与控件跟随生效；同步更新 `<meta name="theme-color">`；监听 `window.matchMedia('(prefers-color-scheme: dark)')` 变化作为浏览器预览/独立窗口回退。
   - `src-tauri/tauri.conf.json`、`src-tauri/src/windows.rs`（`open_diff_window`、`open_merge_window`）、`src-tauri/src/handlers/app.rs`（`update_settings`）：为新建窗口配置初始背景色与解析后的 `theme`；当 `settings.themeMode` 变更时同步所有已打开窗口的原生 `set_theme(...)`。

2. **全局 `z-index` 阶梯统一（根治 Modal 遮挡下拉/右键菜单）**
   - 在 `web/src/lib/base.css` 明确统一层级变量或常量：
     - `--z-branches-popup: 1100`
     - `--z-modal: 1500`（`.modal-backdrop`）
     - `--z-menu: 1700`（`#popup-host` 内的 `.popup` / 右键菜单 / `ComboField` / `OptionsLink` / `SplitButton` 下拉）
     - `--z-tooltip: 2000`（`.tooltip`）
     - `--z-toast: 2050`（`.toast-host`）
   - 彻底解决 Modal 内所有补全下拉、强制推送下拉和右键菜单渲染在遮罩后面不可点的问题。

3. **暗/亮主题对比度与交互态修正（`web/src/lib/base.css`）**
   - 提亮 Dark `--fg-secondary`（当前 `#6f737a` 在 `#2b2d30` 仅 ~2.8:1 → 提升至满足 WCAG AA ≥ 4.5:1，如 `#9da0a8` 级别），调深 Light `--fg-secondary`（当前 `#818594` → `#5a5e6b` 级别），确保选中行（`--bg-selection` / `--bg-selection-inactive`）下的辅助文案、`.ref-label`、`.st-D`（Deleted）、`.st-U`（Conflict）、`.fg-link` 与 `.fg-error` 均清晰可读。
   - 区分 Light `--bg-row-hover` 与 `--bg-current-branch`（当前同为 `#edf3ff`）；增强 Dark `--bg-row-hover`（当前 `#2e3033` 与 `#2b2d30` 仅差 3 RGB）与 Light `--border`（当前 `#ebecf0` 在 `#f7f8fa` 仅 1.1:1）。
   - 将 `.btn:hover:not(:disabled) { filter: brightness(1.08) }` 替换为显式背景/边框 hover token（解决 Light 按钮 hover 发白无反馈）；修复 `.btn-split .btn.arrow` 亮色非主按钮左边框不可见问题。
   - 补齐 `textarea.text-area.error` 错误边框样式；修复 `.checkbox.disabled` 框体自身未降对比度的问题及半选短横线垂直居中微调。
   - 新增公共 `--diff-active-line` CSS 变量（供 Diff 与 Merge 的 `cmTheme.ts` 共用）。
   - 补全 `@media (prefers-reduced-motion: reduce)`（停用 `.spinner` 等旋转/位移动画）与 `@media (pointer: fine) { html { overscroll-behavior: none; } }`，在 `.tree`、`.popup` 补充 `overscroll-behavior: contain`；为 `a`、`.link`、`.radio input`、`.tree` 补 `:focus-visible` 焦点环。

4. **公共基础组件 Bug 清零**
   - `web/src/lib/icons.tsx`（L14-25）：`<Icon>` 补 `alt=""`、`aria-hidden="true"`、`width={size}`、`height={size}`；`onError` 修复绝对 URL 与相对路径比较恒为 `true` 的 404 死循环（改用 `img.getAttribute('src') !== light` 或 `dataset.fallbackTried` 标记）。
   - `web/src/lib/menu.tsx`（L92-107, L196-212, L291-294）：清理 `setTimeout` 防止快速开关（如 `ComboField` 击键重开）泄漏 `document` 全局监听；`visible.length === 0` 时防止 `% 0` 产生 `NaN`；子菜单按 `ArrowLeft` 仅 `closeSelf()` 退回父菜单，不再触发 `closeAll()` 整棵关闭；补充 `ResizeObserver` / `window.resize` 重定位；补 `role="menu"` / `role="menuitem"`；`showMenu` 支持透传自定义 `className`（使 Commit 历史弹窗限宽样式生效）。
   - `web/src/lib/components.tsx`（L37-68, L87-108, L189-224, L330-432, L531-545）：
     - Tooltip：`y` 增加 `Math.max(4, y)` 防顶部裁切；同触发器内部子节点移动不销毁重建 tooltip；在 `scroll` / `wheel` / `keydown` 时关闭。
     - `ActionButton` 补 `type="button"`、`aria-pressed`、`aria-haspopup`、`aria-expanded`；`SplitButton` 下拉箭头补 `aria-label`。
     - `Split`：引入 `ResizeObserver` 动态夹紧 `size` 到 `[min, total - min]`，防止 `1024x680` 下子面板被固定 px 挤成 `0px`；禁止在 `setSize` updater 内调用 `persistValue`。
     - `Tree`：按 `Enter` 调用 `e.preventDefault()` / `e.stopPropagation()`，并优先处理可展开目录/分组节点的展开折叠（不再冒泡到 `DialogFrame` 误提交 Rollback/Push/Rebase）；修复空树按 `ArrowLeft` 与锚点被折叠后 `Shift+Click` 的 `TypeError`；`Home`/`End`/`PageUp`/`PageDown` 补 `e.preventDefault()`；三态复选框通过 ref 同步真实 DOM `el.indeterminate`、补 `aria-checked="mixed"` 与 `onChange`；补 `role="tree"` / `role="treeitem"` / `aria-selected` / `aria-expanded`。
   - `web/src/lib/shortcutText.ts`（L9-20）：`Ctrl+V` 在 macOS 保持显示 `⌃V`（不误转为 `⌘V`），非 macOS 下将 `Cmd+,` 转为 `Ctrl+,`。

---

## 4. Wave 2 (P0/P1) — Shell 壳层、TopToolbar、BranchesPopup 与 Modal/Settings 精修

- **执行者**：`/pi-worker` #1
- **前置依赖**：Wave 1 合并后（依赖新 z-index 阶梯与 `Split` / `shortcutText` / `ModalHost` 底座）
- **独占文件**：
  - `web/src/shell/**`
  - `web/src/dialog/dialogs/ops/simple.tsx`（仅限替换第 57 行旧产品名 `"IdeaGitTool"` → `"Rebased"`）

### 具体改造项
1. **`TopToolbar.tsx` 与 `shell.css`**
   - `.repo-tabs` 改为可收缩横向滚动容器（`min-width: 0; overflow-x: auto; scrollbar-width: none`），`.top-toolbar .drag-fill` 设置 `min-width: 48px`，保证打开 3+ 仓库时右侧按钮不溢出且始终保留原生窗口拖拽热区。
   - 未打开任何仓库时隐藏多余 `<Separator />`（`TopToolbar.tsx:64`）。
   - `.repo-tab` 改为可键盘访问的语义控件（或补 `role="tab"` + 键盘处理），关闭按钮补 `aria-label`；`.branch-pill .ahead-behind` 补 `font-variant-numeric: tabular-nums` 与 `:focus-visible`。
2. **`App.tsx`**
   - 修复 `startConsoleDrag`（`App.tsx:679-686`）：改为基于 `startY` + `startHeight`（或 `window.innerHeight - ev.clientY`）计算高度，避免一拖拽即塌缩为 `120px`；拖拽期间锁定 `body` 光标与 `user-select: none`。
   - 修复全局快捷键 `useEffect`（`App.tsx:618-659`）：补充依赖数组（或 stable ref）消除每次渲染解绑/重绑；当 `modals.length > 0` 时阻止背景工作台快捷键穿透执行。
   - 修复折叠侧栏 Commit 图标点击（`App.tsx:821`）：同时调用 `setSideView('commit')`。
   - `TabNotice` 重试保留 `history` / `compare` 参数；`.tab` 与 `.side-switch` / `.side-stripe-button` 补语义化、`aria-label` 与 `:focus-visible`。
3. **`BranchesPopup.tsx` 与 `shell.css`**
   - 外层 `.branches-popup` 设为 `display: flex; flex-direction: column; max-height: calc(100vh - 16px)`，与 Wave 3 约定将内层类名统一为 `.branches-tab.is-popup`（消除内层误命中 `.popup { position: fixed }` 导致的测量失效与双层边框）。
   - 外部点击守卫放行 `target.closest('.popup')` 与 `branchPillRef.current`（解决点击分支子菜单/设置项误关主弹窗、以及点 pill 关后又立刻重开）。
   - 接入 `ResizeObserver` 与 `window.resize` 重定位夹紧，避免异步加载前后跳位或 `1024x680` 下底部裁切。
4. **`ModalHost.tsx` 与 `SettingsModal.tsx`**
   - `ModalHost`：打开前记录 `previousActiveElement`，关闭时恢复焦点；`trapTab` 过滤隐藏或零尺寸不可聚焦节点；补 `role="dialog"` / `aria-modal="true"`；`.modal-body` 补 `overscroll-behavior: contain`。
   - `SettingsModal`：`<input>` 改用 `onInput` 替代 `onChange`；补充 `Enter` / `Cmd+Enter` 提交与 `Saving…` 提交态；`consoleLineLimit` 改用 `type="number" inputMode="numeric"` 并对非法数值给出内联错误提示；标题移除尾部省略号；关闭按钮补 `aria-label` 与 `data-tip`。
5. **`ToastHost.tsx`、`GitConsole.tsx`、`WelcomeView.tsx`、`WorktreesView.tsx`**
   - `ToastHost`：补 `aria-live="polite"`、手动关闭按钮、悬停暂停自动消失、修复 `.slice(-7)` 丢弃 Toast 时的定时器泄漏；完成态移除 `.indeterminate` 动画；补 `prefers-reduced-motion`。
   - `GitConsole`：`.console-time` 改用可读前景色（不用 `--fg-disabled`）；时间格式改用 `Intl.DateTimeFormat`；`.console-body` 补 `overscroll-behavior: contain` 与 `content-visibility: auto`。
   - `WelcomeView`：`Clone from VCS…` 接入已有 `ops.clone` 弹窗（`Create New Repository…` 若仍占位则清晰标注禁用或状态）；`welcome-recent-item` 改为 `<button type="button">` 且内部容器补 `min-width: 0`；`.welcome` 改用 `margin: auto 0` 居中以防止小屏顶部裁切。
   - `WorktreesView`：区分错误态样式并补充重试操作。

---

## 5. Wave 3 (P1) — Commit 侧栏与 Branches 弹窗内容精修

- **执行者**：`/pi-worker` #2（可与 Wave 2 通过独立 `git worktree` 并行）
- **独占文件**：`web/src/commit/**`

### 具体改造项
1. **防布局挤压与横向溢出**
   - `commitTab.tsx:430`：下调 `CommitPanel` 默认高度 `initial`（`290` → `200`），配合 Wave 1 `Split` 夹紧确保 `1024x680` 下开启 Git Console 时 `ChangesTree` 仍有可用空间；窄侧栏（180px~240px）下 `.changes-toolbar` 与 `.tw-tabs` 不溢出。
   - `commit.css:190-193`：将 `.changes-tree .tree-row .label { flex-shrink: 0; max-width: 80% }` 改为 `flex: 1 1 auto; min-width: 0;`，确保深层目录文件正确省略且不把右侧 `Resolve` 冲突链接挤出视口；文件行 tooltip 补充状态名（Modified/Added/Deleted/Conflict/Unversioned）以区分颜色相近的状态。
2. **CommitPanel 交互、快捷键与按钮栏修复**
   - `commitPanel.tsx:145-155`：`Cmd+O` 补充 `e.stopPropagation()` 防穿透触发选仓；`Cmd+Shift+K` 补充 `!e.shiftKey` 守卫避免既 Commit 又 Push；`CommitTab` 外层树聚焦时同步支持 `Cmd+Enter` 提交；调整或补充不与 macOS 最小化（`⌘M`）冲突的历史快捷键；移除首次挂载时自动抢焦点（`commitPanel.tsx:66-68`）。
   - `commitPanel.tsx:167-202`：主按钮 `Commit` 增加 `primary` 视觉区分；移除 `.commit-buttons` 中 `.spacer` 产生的 16px 死间距，避免 `Commit and Push…` 在 260px 侧栏提前截断；`busy` 状态避免突然插入 spinner 导致按钮宽度抖动；合并态下同时禁用 `.amend-target` 并修正禁用态 `cursor: default`。
   - `commitPanel.tsx:129-131, 221-231`：Commit Options 弹窗显式向上锚定（避免 Git Console 展开时盖住 Commit 按钮栏）；`Author` 输入框改用 `onInput` 防止回车丢字，补 `name`/`autocomplete="off"`/`spellCheck={false}`；`message-error` 加 `role="alert"` 并联动 `textarea.error`。
   - `commitTab.tsx:327, 372-375`、`shelfTab.tsx:165-166`、`stashTab.tsx:99-176`：无选中项时正确禁用 Rollback / Shelve / Delete / Show Diff；`StashTab` 补齐 `Ctrl+D`/`F4` 快捷键处理并将按钮组 tooltip 拆至单个按钮。
3. **BranchesPopupContent 全面修复**
   - `branchesPopupContent.tsx:298, 314` & `commit.css:203-209`：加载态与已加载态统一使用 `.branches-tab.is-popup`（不再复用 `.popup`），尺寸改响应式 `width: min(420px, calc(100vw - 16px))`、`max-height: min(440px, calc(100vh - 100px))`；`.branches-list` 补 `padding-bottom: 6px`、`overflow-x: hidden`、`overscroll-behavior: contain`，`scrollTo` 计入顶部 6px padding 消除末尾行裁切。
   - 修复 `move()` 在搜索无匹配时误选 `'empty'` 行；补齐 `Home`/`End` 快捷键与 `PageUp` 边界保护；修复 speed-search 跳转焦点时首字母被吞；执行顶部动作或双击 checkout 分支后调用 `onCloseRequest?.()`；卸载时清理 `clickTimer`；`Escape` 补 `preventDefault()`/`stopPropagation()`；靠右时子菜单向左翻转避免遮挡主弹窗；快捷键文案经 `formatShortcut(...)` 渲染；补 `.branches-row.current` 高亮样式；`.branches-inout` / `.branches-shortcut` 补 `flex: none` 与 `tabular-nums`。
4. **无障碍与格式化细节**
   - `commitSidebar.tsx` Tab、`commitPanel.tsx` `.amend-target`、`commitTab.tsx` `.conflict-link` / banner 链接、`branchesPopupContent.tsx` 星标与更多按钮改用语义 `<button>` 并补 `:focus-visible` / `:focus-within`。
   - `format.ts:14` 改用 `Intl.DateTimeFormat`；`.tab-badge` 移除多余 `margin-left: 6px` 并补 `tabular-nums`。

---

## 6. Wave 4 (P1/P2) — Log 视图视觉打磨、键盘流与万级提交性能优化

- **执行者**：主脑先明确 `store.ts` 切片订阅接口，再由 `/pi-worker` #3 执行
- **独占文件**：`web/src/log/**`

### 具体改造项
1. **万级提交性能核心优化**
   - `store.ts`：
     - 维护 `hashToIndex: Map<string, number>`，将 `indexOfHash()` / `rootOf()` 从 `O(N)` 线性扫描降为 `O(1)`。
     - 缓存 `selectedRows`（仅在选区或已加载对应行变化时更新），根治当前每次渲染对全量 `rows` Map 做 `O(N log N)` 排序的问题。
     - 拆分细粒度订阅（或使 `SignatureCell` 不各自订阅全量 store），消除全局 `emit()` 导致的 45+ 组件无效重渲染。
     - `Cmd+A` / `Shift+Click` 触发的 `ensureRows` 改为分批串行/受控并发拉取，避免瞬发数百个 `rows` RPC。
     - `anyOutsideHead` 增量维护，不每次扫描全部缓存行。
   - `table.tsx` & `LogTabView.tsx`：
     - 列宽拖拽期间在局部 state / CSS 变量更新，**不在 `mousemove` 中调用 `s.emit()`**，仅在 `mouseup` 落盘持久化。
     - `onScroll` 使用 `requestAnimationFrame` 节流；行渲染拆出 memo 组件并以 `transform: translateY(...)` 定位。
     - `LogTabView.tsx` 的 `<datalist>` 与筛选菜单对超大 ref/author 列表按输入过滤或限制首屏渲染数量。
2. **提交图谱、Badge、列头与窄屏适配**
   - `graph.tsx`：
     - 调整主线宽至 `2px` 提升清晰度，修复虚线 `stroke-dasharray` 与 `round` 端帽黏连问题。
     - HEAD 空心圆改为纯描边环或随行背景变色（修复当前硬编码 `fill="var(--bg)"` 在选中/悬停行露底问题）。
     - 移除 `.graph { overflow: visible }`，防止多分支图谱溢盖提交标题；平滑/缓存 `gw` 宽度，避免滚动时左右抖动；挂载时同步初始化图谱主题修复 Light 模式初始暗色。
   - `log.css`、`refs.tsx`、`table.tsx`：
     - 修复 `.ref-label .ref-icon` 特异性被 `base.css` 压成 `10px` 的问题（恢复 `14px`）。
     - 为 `.refs` 设合理 `max-width` 并保证超长时**优先保留 HEAD / 当前分支**（不再从左侧先裁掉 HEAD）；Details 详情区的 `.refs` 允许 `flex-wrap: wrap` 完整展示。
     - `refs.tsx:79` key 补充 ref 类型，避免同名分支与 Tag 碰撞。
     - 补齐 `LogTable` 表头（Subject / Author / Date / Hash）与列宽上限夹紧，使列宽拖拽条随水平滚动同步对齐；为 `.filter-bar` 与右侧工具栏补底部分割线。
     - 窄屏下 `.search-field` 支持弹性收缩（如 `flex: 1 1 160px; max-width: 220px`），`.go-to` 限制 `max-width: calc(100% - 24px)` 防止 `1024x680` 下被裁切。
     - 统一 `LogTabView` 与 `changes.tsx` 的 `Split` 持久化（对齐 `LogUiSettings` 与 `detailsHeight` 读写 key）。
3. **键盘流与无障碍**
   - `LogTabView.tsx`：当活动 Log Tab 无模态弹窗遮挡且焦点不在其他输入框时，放宽 `el.contains` 守卫，保证切换到 Log Tab 或关闭弹窗后 `⌘F` / `⌘L` / `Alt+G` / `F5` / `⌘R` 正常工作；`GoTo` 回车跳转后调用 `focusLogTable(s)` 归还焦点；明确快捷键修饰键判断（`!shift && !alt`）。
   - `table.tsx:180`：复制 hash 增加 `!e.shiftKey`，消除与 `Cmd+Shift+C`（Git Console）冲突；`filterBar.tsx:89` `ArrowDown` 补 `preventDefault()`；同步 Refresh 文案与实际按键；`menus.ts:105` 统一多托管平台名称。
   - 补齐 `Intl.DateTimeFormat`、`tabular-nums`（日期/Hash/Ahead-Behind）、`:focus-visible`、语义 `<button>`、`role="grid"`/`row`、`aria-live` 与 `prefers-reduced-motion`。

---

## 7. Wave 5 (P1/P2) — Diff / Blame 与 3 栏 Merge 深度精修与大文件性能

- **执行者**：可拆分为两步——`web/src/diff/**` 可交 `/pi-worker` #4；`web/src/merge/**` 核心滚动/SVG/安全逻辑建议主脑直做
- **独占文件**：`web/src/diff/**`, `web/src/merge/**`

### 具体改造项
1. **主题接通、对比度修复与无闪烁切换**
   - `merge.css`：接通 11 个已声明未使用的变量（`--mg-*-inner`、`--mg-*-border`、`--mg-divider-bg`、`--mg-line-number`），大幅提升暗色冲突块/行内高亮（当前低至 1.12:1 ~ 1.34:1）与 30px 分隔带边界清晰度。
   - `cmTheme.ts`：接入 Wave 1 在 `base.css` 定义的 `--diff-active-line`；为未聚焦编辑器选区配置 `--bg-selection-inactive`；提升 Light `t.invalid` 对比度；统一 Diff 与 Merge 的代码字号和行高。
   - `diff.css` & `BlameView.tsx`：提高暗/亮注释在 Deleted / Conflict 行上的对比度；Blame 渐变色改 CSS token 并保障前景可读性；Unified Diff 增加 `+`/`-` 标志列提升可辨识度。
   - `merge/main.tsx`：`boot()` 中并行请求 `app.getState` 先应用主题再构造 `MergeController` 与 3 个 CodeMirror 实例，并在预览/异常分支也保持主题订阅，根治启动错色闪烁与二次重配。
   - `DiffViewer.tsx` & `BlameView.tsx`：将语法高亮从内联 `style="color:#..."` 改为基于 CSS class（由主题变量映射色彩），实现 Light/Dark 秒切零闪屏。
2. **3 栏 Merge 安全性、同步滚动与 SVG 流畅度**
   - **安全修复（`merge/main.tsx:325-334`）**：删除确认弹窗时全局拦截 `Enter` 强行执行 `ask.answer(true)` 的逻辑（防止 Tab 选中「取消」按 Enter 误触发「放弃更改」）；补全 Modal 焦点陷阱、焦点恢复及 `aria-labelledby`/`aria-describedby`；`Esc` 优先关闭 `.mg-balloon`，`iterative` 模式下保留未保存确认；补齐两个 `useEffect` 依赖数组；实现 `MergeController.destroy()` 清理 `EditorView` 与 observer。
   - **同步滚动与 SVG 连接带（`controller.ts`, `engine.ts`）**：
     - 用按面板追踪的防回环机制替代单布尔 `rAF` `syncing` 锁；增加首尾行边界夹紧与折叠区块真实行跨度 `[l0, l1)` 插值；在异步语言加载/展开折叠/窗口 resize 后重校左栏 RTL 横向滚动位置。
     - `paint()` 循环外提 3 次 `getBoundingClientRect()` 避免每帧 `6×N` 布局回流；复用 `<path>` DOM 池，并添加 `--mg-*-border` 上下 1px 描边与 `y=0` 边界防裁切。
     - 缓存 `iconUrl` 回调，修复 `OperationsMarker.eq` 每次按键都判定不等从而重建 gutter DOM 的问题。
   - **工具栏与状态栏（`merge/main.tsx`, `merge.css`）**：未解决冲突数 `> 0` 时用 `--status-conflict` 醒目提示并修复单复数拼接错误；补 `aria-live="polite"`、`tabular-nums`、`.mg-title` `data-tip`、Apply 按钮 `shortcut="Ctrl+Enter"`、`900x520` 窄屏防溢出与 `.mg-ask` 高度防溢出；gutter ops 与 fold 改用语义 `<button>`（fold tooltip 显示隐藏行数）。
3. **DiffViewer & BlameView 溢出与大文件性能**
   - `diff.css`、`DiffViewer.tsx`、`BlameView.tsx`：放开代码行横向滚动（并可选提供软换行切换）；行号列支持 5 位以上行号不裁切；修复 `.diff-title` 内层 `<span>` 省略号与 `data-tip`；`diff/main.tsx` 读取并透传 `oldPath`；高亮当前 `F7` 焦点块；独立窗口支持 `Esc` 关闭与全局 `F7`/`Shift+F7`。
   - **大文件性能优化**：将 `cmTheme.ts:124-134` `highlightTree` 回调内的线性扫描替换为单调游标/二分查找（`O(tokens × lines)` → `O(tokens + lines)`）并缓存 `domHighlighter`；为 `DiffViewer` 与 `BlameView` 引入虚拟列表并缓存 `innerRange`（及 `BlameView` 作者颜色 `Map`）；`BlameView` 将点击选中提交限制在 `.annotate` `<button>` 上，恢复代码区正常划词复制。

---

## 8. Wave 6 (P2) — 布局记忆、收尾清理与全量验收

- **执行者**：主脑 + 独立 `df-review` 子代理
- **独占文件**：
  - `src-tauri/src/lib.rs`, `src-tauri/src/windows.rs`（主窗口宽高与位置持久化）
  - `web/src/shell/App.tsx`（`sideView` 与 `activeTabId` 持久化）
- **具体改造项**：
  1. 持久化主窗口宽高与屏幕位置（恢复时校验屏幕边界防落到屏外），持久化左侧栏当前视图（Commit / Worktrees）及上次激活的工作区 Tab。
  2. 执行完所有 Wave 后，请用户确认清理调试过程中产生的根目录临时 `.pnpm-store`（如有）。
  3. 由独立 `df-review` 子代理对全部改动做一次无上下文污染的合并前审查，阻塞项清零后打正式 macOS App 验证。

---

## 9. 四层验收闭环（每个 Wave 完成必走）

1. **第一关：静态构建与安全门禁**
   ```bash
   pnpm --dir web typecheck
   pnpm --dir web build
   node scripts/l10n-check.mjs
   rg -n "innerHTML|outerHTML|dangerouslySetInnerHTML|document\.write|\beval\(|new Function" web/src
   # 若改动了 src-tauri/ 或 tauri.conf.json：
   cargo check --workspace --all-targets
   cargo test -p rebased-rs
   ```
2. **第二关：无头浏览器 DOM 与双主题截图自查**
   - 启动 `pnpm --dir web exec vite preview --port 4173`，使用 `playwright-cli --browser=webkit`（未全局安装时使用 `npx @playwright/cli` 或本机 Chromium）访问 `/`、`/diff.html`、`/merge.html`（注入轻量 `window.__TAURI_INTERNALS__` mock 数据）。
   - 覆盖 **`1024x680`（最小窗口）+ `1280x800`** 与 **Light + Dark** 四个矩阵组合：检查 `console`/`pageerror` 零报错、`scrollWidth <= clientWidth` 无水平溢出、弹窗/菜单不被裁切，并直接查看截图确认对比度与对齐。
3. **第三关：真机 macOS `WKWebView` 核验**
   - 热更新（`pnpm --dir web dev` + `cargo run -p rebased-rs`）或打包（`pnpm dlx @tauri-apps/cli@2 build --bundles app` 后运行 `rebased .`）。
   - 核验标题栏左侧 ~76px 红绿灯安全区、空白热区拖拽、系统主题跟随无闪屏、3 栏 Merge 连接带对齐与流畅度。
4. **第四关：1 分钟终审 Checklist**
   - `1024x680` 下 BranchesPopup、Modal 内下拉菜单、右键菜单全部完整可见且可点；
   - Commit 树深层目录不挤掉 `Resolve` 按钮，Log 图谱不盖标题且万级提交滚动顺滑；
   - 全弹窗 `Esc` / `⌘Enter`（含 Merge 确认弹窗按钮焦点安全）、Log `⌘F` 与 `⌃V` 分支弹窗全键盘流无误。
