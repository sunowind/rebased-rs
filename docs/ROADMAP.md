# Rebased-rs 后续迭代计划（Roadmap）

> 定位：先稳住 IDEA Git 工作流的流畅度与日常可用性，再通过低风险视觉质感升级摆脱「老派 IDE 面板生硬感」，最后向 Hunk 级提交、Reflog 与 Worktree 多 Agent 工作台演进。

---

## M1：日用流畅度与高频刚需（当前基线加固）

目标：能够稳定脱离 IDE 当作主力 Git 桌面端日常使用，无明显卡顿与交互卡手。

- [ ] **日常截图 Bug 清零**：通过 `ui-screenshot-fix` 闭环持续修复真实使用中的布局、快捷键、焦点、弹窗边界与滚动细节。
- [x] **外部工具联动（Open In…）**
  - 在 `SettingsModal` 新增外部编辑器（Cursor / VS Code / Zed / 自定义命令）与终端（Ghostty / iTerm2 / Terminal）配置。
  - 在 Commit 变更树、Log 文件列表、Diff Viewer、Blame（带行号）与 Worktree 上支持一键「在编辑器打开 / 在 Finder 显示 / 在终端打开 / 在浏览器打开 Remote」。
- [x] **Commit 身份与 Hook 失败体验**
  - 在 Commit 面板直观展示当前生效的 `user.name <email>` 与签名状态，减少多账号误提交。
  - Pre-commit / commit-msg Hook 失败时提供清晰错误展示与一键 `--no-verify` 重试入口。
- [x] **真仓性能与流畅度摸底**
  - 在大型仓库验证启动首绘、切仓、Log Graph 滚动、FSEvents 刷新延迟，按实测结果将高频只读热路径逐步接入 `gix`。

---

## M2：视觉质感升级（「换皮不换骨」，零架构风险）

目标：不重构核心组件架构，仅通过 **CSS Token、表面层级、排版细节与默认态减法** 消除当前界面「平面发灰、线条密集、生硬」的观感，向 macOS 原生质感（Fork / Zed 风格）靠拢。

- [x] **Surface 三层色阶与去线化（`web/src/lib/base.css`、`shell.css`）**
  - 拉开侧栏背景（柔和微灰 / 深炭灰）、主画布背景（纯净白 / 深黑）与浮层（Popups / Modals 柔和阴影 + 细描边）的层次对比。
  - 弱化或合并内部冗余 `1px` 硬边框，降低整体视觉噪音。
- [x] **默认布局减法（释放横向呼吸感）**
  - 因顶栏已提供悬浮 `BranchesPopup`，评估将 Log 内置 Branches 侧栏默认设为收起态（仍可一键展开），为主内容区 Commit Graph 释放 ~220px 横向空间。
  - 收敛工具栏与次级按钮的 hover/active 反馈、圆角与间距节奏，去掉生硬感。
- [x] **Log 列表、Ref Pill 与详情区排版精修（`web/src/log/log.css`）**
  - 优化 Commit 行高与垂直居中节奏，拉开 Subject（主）、Author / Date（次，等宽数字）的字重与灰度层级。
  - 精修本地/远程分支与 Tag 的 Pill 样式（柔和背景、清晰主分支高亮）及选中行过渡态。
- [x] **Commit 侧栏与 Diff/Merge 视觉统一**
  - 统一输入框、Textarea、Primary Button 的细腻边框与焦点环；微调 Diff/Merge 分割带与高亮色透明度，减少刺眼感。

---

## M3：超越 IDEA 的核心能力与差异化演进

目标：补齐重度 Git 用户的核心缺口，并围绕多分支/多 AI Agent 并行开发建立差异化壁垒。

- [ ] **Hunk / 行级部分提交与 Diff 轻度编辑**
  - 支持在 Working Tree Diff 中按 Hunk 甚至按行勾选提交、单独 Rollback 单个 Hunk、移动 Hunk 到其他 Changelist。
  - 支持在 Diff Preview 中直接轻度编辑工作区文件（如随手删调试日志）。
- [ ] **可视化 Reflog（历史改写安全网）**
  - 图形化浏览 `git reflog` 轨迹、预览变更，一键 `Checkout` / `Reset` / `Create Branch Here`。
- [ ] **Worktree 一等公民化（多 Agent 协同工作台）**
  - 将主仓与各 Worktree 归组展示，直观显示各自当前分支、脏文件数、Ahead/Behind。
  - 支持跨 Worktree 对比 Diff、通过 Shelf/Patch 搬运未提交改动，以及合并后一键清理 Worktree + 删除分支。
- [ ] **全局 Command Palette（`Cmd+Shift+P`）**
  - 键盘流模糊直达：切仓库、切分支、跳 Commit、打开文件历史、执行任意 Git Action。
- [ ] **进阶 Git 与轻量 Forge 支持**
  - 图形化 Git Bisect、Submodule/LFS 识别、图片 Diff（并排/滑块对比）。
  - Workspace 多仓库编组保存与一键打开。
  - 复用本机 `gh` / `glab` CLI 轻量展示 PR/MR 编号与 CI 状态灯。
