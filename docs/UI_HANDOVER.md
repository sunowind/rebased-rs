# Rebased-rs UI 优化交接文档（UI Handover）

> 本文档面向新开会话的 UI / 交互优化工作。当前后端引擎、Tauri 宿主、8 大 RPC 命名空间、3 栏 Merge WASM 打包与 `rebased .` 终端 CLI 均已完成并通过 547 项自动化测试与独立 `df-review` 评审（`APPROVED`）；后续聚焦**视觉精雕、macOS 原生融合与交互流畅度**。

---

## 1. 仓库与启动方式

- **仓库根目录**：`/Users/jianxiao/Project/personal/projects/rebased-rs`
- **前端技术栈**：Vite 6 + Preact 10 + TypeScript 5.8 + CodeMirror 6 + 1156 个 IntelliJ `expui` SVG 图标
- **三种常用启动方式**：
  1. **前端热更新开发（改 CSS / TSX 最快）**：
     ```bash
     # 终端 1（Vite 1420 端口，自动增量编译 WASM ~0.5s）
     pnpm --dir web dev
     # 终端 2（原生 macOS 宿主窗口）
     cargo run -p rebased-rs
     ```
  2. **无需 Vite，直接加载 `web/dist` 启动**：
     ```bash
     pnpm --dir web build
     cargo run -p rebased-rs --features tauri/custom-protocol
     ```
  3. **打正式 macOS App 并用终端 `rebased .` 验证**：
     ```bash
     pnpm dlx @tauri-apps/cli@2 build --bundles app
     # 产物：target/release/bundle/macos/Rebased.app
     # 已安装 ~/.local/bin/rebased，可在任意仓库运行：
     rebased .
     ```

---

## 2. 前端架构地图（`web/src/`）

三个 HTML 入口（见 `web/vite.config.ts`）：
- `web/index.html` → 主工作台窗口（`main`）
- `web/diff.html` → 独立 Diff / Blame 窗口（`diff-*`）
- `web/merge.html` → 独立 3 栏 Merge 冲突窗口（`merge-*`）

核心模块路径：

| 目录 / 文件 | 职责 | 关键样式 / 主题入口 |
|---|---|---|
| `web/src/lib/` | 公共基础库：主题 CSS 变量、通用组件、图标、快捷键、l10n、右键菜单、RPC 桥 | `base.css`、`theme.ts`、`components.tsx`、`icons.tsx`、`menu.tsx` |
| `web/src/shell/` | 桌面主壳：Overlay `TopToolbar`、可拖拽分割栏、多标签页、浮层 `BranchesPopup`、`WorktreesView`、`GitConsole`、`ModalHost`、`SettingsModal`、`ToastHost`、`WelcomeView` | `App.tsx`、`shell.css`、`TopToolbar.tsx` |
| `web/src/commit/` | 左侧 Commit 工具窗：Changelists 树、Unversioned、Shelf、Amend/Commit 选项、Branches 弹窗内容 | `index.ts`、`commit.css`、`commitSidebar.tsx`、`branchesPopupContent.tsx` |
| `web/src/log/` | 多实例 Git Log 视图：Canvas/SVG 提交图谱、筛选栏、虚拟列表、详情/变更树、内嵌 Diff 预览 | `LogTabView.tsx`、`log.css`、`graph.ts`、`menus.ts` |
| `web/src/diff/` | CodeMirror 6 双栏/统一 Diff 视图与 Blame 视图 | `DiffViewer.tsx`、`BlameView.tsx`、`cmTheme.ts`、`diff.css` |
| `web/src/merge/` | 3 栏 Merge 冲突解决窗口 + Rust WASM 同步桥 | `main.tsx`、`controller.ts`、`wasmBridge.ts`、`merge.css` |
| `web/src/dialog/` | 27 个 IntelliJ 风格模态弹窗（Commit / Log / Ops / Confirm） | `frame.tsx`、`dialog.css`、`dialogs/{commit,log,ops}/` |
| `web/src/types/generated.ts` | `ts-rs` 自动生成的 96 个 DTO（**禁止手改**，改 Rust 类型后跑 `bash scripts/gen-types.sh`） | — |

### 宿主端窗口配置参考
- `src-tauri/tauri.conf.json`：主窗口 `titleBarStyle: "Overlay"`、`hiddenTitle: true`、`1280x800`（最小 `1024x680`）。
- `src-tauri/src/windows.rs`：主题解析（`auto`/`light`/`dark`）、独立 Diff/Merge 窗口尺寸与标题栏配置。
- `web/l10n/bundle.l10n.zh-cn.json`：中文本地化字典（所有新增 UI 文案用 `t('...')`，改动后必跑 `node scripts/l10n-check.mjs`）。

---

## 3. 建议优先推进的 UI 优化清单

按真机使用体感排序（建议先由用户截图指出痛点，再逐项小步收敛）：

### P0 — macOS 原生窗口与高频视觉瑕疵
1. **Overlay 标题栏融合与拖拽热区**：检查 `TopToolbar` 左侧红绿灯安全边距（~76px）、空白区 `data-tauri-drag-region` 拖拽流畅度、以及按钮/下拉框是否误拦截拖拽。
2. **暗/亮主题一致性与对比度**：巡检 `theme.ts` 与 `base.css`、`cmTheme.ts`、`merge.css`、`log.css` 在 Light/Dark 下的边框线、选中行、禁用态、Diff 增删色与分支 Pill 对比度，消除系统切换主题时的闪烁。
3. **窗口/弹窗层级与溢出**：检查 `BranchesPopup`、`Menu`、`ModalHost` 在小窗口（`1024x680`）下的定位裁剪、滚动条样式（macOS overlay scrollbar）与 `z-index` 叠压。

### P1 — 信息密度、对齐与交互打磨
4. **Log 视图观感**：提交图谱连线粗细与节点圆点对齐、分支/Tag Badge 截断策略、表头列宽拖拽与持久化、详情区与 Diff 预览区分割比例。
5. **Commit 侧栏与文件树**：目录折叠/展开缩进、文件状态色（Modified/Added/Deleted/Conflict/Unversioned）、Checkbox 对齐、Commit 消息框与按钮栏间距。
6. **独立 Merge 3 栏窗口**：左右/中间 3 个 CodeMirror 面板同步滚动对齐、SVG 连接带曲线平滑度、工具栏图标提示与冲突计数状态条。
7. **键盘导航与焦点管理**：全弹窗 `Esc` 关闭 / `⌘Enter` 提交、Log 列表方向键与 `⌘F` 搜索聚焦、macOS 快捷键徽标（`⌘`/`⌥`/`⇧`）统一展示。

### P2 — 性能、空态与布局记忆
8. **大仓库流畅度**：万级提交下 `LogTabView` 滚动帧率与大文件 `DiffViewer` 渲染延迟压测。
9. **空态 / 加载态 / 长操作反馈**：`WelcomeView` 视觉精修、Fetch/Push/Rebase 进度条与可取消状态、`ToastHost` 堆叠与自动消失动效。
10. **布局持久化**：记住主窗口宽高/位置、侧栏宽度、Git Console 展开高度与上次激活的标签。

---

## 4. 协作与验收规范（给新会话的建议）

- **截图驱动**：先让用户在真机运行 `Rebased.app` 并提供问题区域截图（或按需跑 Playwright/CDP 截图），避免无依据盲改 CSS。
- **范围控制**：UI 精雕优先限定在 `web/src/**`（除非涉及窗口属性或 `titleBarStyle` 才动 `src-tauri/src/windows.rs` / `tauri.conf.json`）。
- **视觉验收**：改动前/后均对照截图检查亮暗双主题与最小窗口尺寸（`1024x680`）。
- **必跑验证门禁（每次提交前）**：
  ```bash
  pnpm --dir web typecheck
  pnpm --dir web build
  node scripts/l10n-check.mjs
  # 若改了 Rust / 窗口配置：
  cargo check --workspace --all-targets
  cargo test --workspace
  ```
- **安全红线**：禁止在 `web/src/**` 引入 `innerHTML` / `dangerouslySetInnerHTML` / `eval`；禁止手改 `web/src/types/generated.ts`。
