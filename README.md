# rebased-rs

基于 **Tauri 2 + Rust + Preact/CodeMirror 6** 重构的 macOS 轻量级 IntelliJ / Rebased 风格 Git 桌面客户端。

参考实现：[`vs-idea-gittool`](https://github.com/PGshen/vs-idea-gittool)（v0.5.0，Apache-2.0）。

## 核心特性目标

- **纯 Rust Git 引擎（`rebased-core`）**：异步 Git 执行与 Console 镜像、FSEvents 精准监听、多仓库状态缓存、Commit Graph 增量布局与长边裁剪、无工作区历史改写（Git 2.40+）。
- **纯 Rust Diff / 3-Way Merge 算法（`rebased-merge`）**：MyersLCS、MergeModel、ByWord/Magic Resolve 单一 Rust 实现，同时编译为 Native 与 WASM，驱动零延迟的独立窗口三栏合并器。
- **IntelliJ 核心工作流**：无暂存区勾选提交、Changelists、Shelf（含 untracked）、Stash、悬浮 Branches Popup、Interactive Rebase、Update Project（Smart Stash/Shelve）、Worktrees、File History & Blame。
- **macOS 原生桌面体验**：Overlay 融合工具栏、原生菜单栏与 macOS IntelliJ 快捷键、独立原生三栏 Merge 窗口、登录 Shell 环境自动继承、CLI 启动入口。

## 文档

- 详细架构与分阶段重构计划：[docs/PLAN.md](docs/PLAN.md)

## 许可

Apache-2.0（复用 IntelliJ Platform `expui` 图标时需保留原 `NOTICE` 声明）。
