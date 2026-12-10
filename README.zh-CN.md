# Rebased-rs

[English](./README.md) | 简体中文

基于 **Tauri 2 + Rust + Preact + CodeMirror 6** 构建的 macOS 轻量级原生 Git 桌面客户端，提供 **IntelliJ / Rebased** 风格工作流。

> 本项目的交互与工作流主要参考自 [`vs-idea-gittool`](https://github.com/PGshen/vs-idea-gittool)（Apache-2.0），其本身复刻了 [Rebased](https://github.com/detachhead/rebased) 与 [IntelliJ Platform](https://github.com/JetBrains/intellij-community) 的 Git 使用体验。

## 核心特性

- **纯 Rust Git 引擎（`rebased-core`）**：异步 Git 执行与实时 Console 镜像、基于 FSEvents 的精准文件监听、多仓库状态缓存、Commit Graph 增量布局与长边裁剪、无工作区历史改写（Git 2.40+）。
- **纯 Rust / WASM 统一三栏合并（`rebased-merge`）**：MyersLCS、`MergeModel` 与 ByWord / Magic Resolve 单一 Rust 实现，同时编译为 Native 与 WebAssembly，驱动零延迟独立窗口三栏合并器。
- **IntelliJ 核心工作流**：
  - 无暂存区勾选提交、**Changelists**、**Shelf**（支持 untracked 文件）与 **Stash**
  - 悬浮 **Branches Popup**、**Interactive Rebase**、**Update Project**（Smart Stash / Shelve）、**Worktrees**、**File History** 与 **Annotate / Blame**
  - 提交身份（`user.name <email>` 与签名状态）预览，以及 Git Hook 失败诊断与一键 `--no-verify` 重试
- **键盘优先与 macOS 原生体验**：
  - 全局 **Command Palette**（`Cmd+Shift+P` / `Cmd+P`）：模糊搜索快速切换仓库、分支、常用 Git 操作、视图、主题与语言
  - macOS Overlay 融合标题栏、原生菜单栏、IntelliJ macOS 快捷键、登录 Shell 环境变量自动继承与 `rebased` CLI 启动入口
  - 外部工具联动（**Open In…** Cursor / VS Code / Zed / Ghostty / iTerm2 / Terminal / Finder / 浏览器打开 Remote）

## 项目状态

Rebased-rs 已可作为 macOS 主力 Git 客户端日常使用，当前处于**体验维护与细节打磨阶段**（核心功能与 UI 均已落地，后续按需演进）。

- **支持平台**：以 macOS 为主（在 macOS 上构建与验证）。

## 架构概览

```text
rebased-rs/
├── crates/
│   ├── rebased-core/        # 异步 Git 引擎、FSEvents 监听、Commit Graph、SQLite 状态缓存
│   ├── rebased-merge/       # 纯 Rust Diff 与 3-Way Merge 算法（MyersLCS、Magic Resolve）
│   ├── rebased-merge-wasm/  # wasm-bindgen 桥接层，将 rebased-merge 编译为 WASM
│   └── rebased-types/       # 共享 serde + specta DTO（tauri-specta → web/src/types/bindings.ts）
├── src-tauri/               # Tauri 2 桌面壳、原生菜单与多窗口管理
├── web/                     # Preact + TypeScript + CodeMirror 6 前端界面
└── scripts/                 # WASM 构建、bindings.ts 生成、本地化校验与 CLI 安装脚本
```

## 下载与安装

预编译的 macOS `.dmg` 安装包（Apple Silicon）发布在 [GitHub Releases](https://github.com/sunowind/rebased-rs/releases)。

> **macOS 首次打开提示**：当前发布包未进行 Apple 开发者公证，首次打开若提示“已损坏”或“无法验证开发者”，将 `Rebased.app` 拖入 `/Applications` 后在终端执行一次即可：
> ```bash
> xattr -cr /Applications/Rebased.app
> ```

## 从源码构建

### 环境要求

- **macOS**（Apple Silicon 或 Intel）
- **Rust** 工具链（`rustup`）及 WASM 编译目标：
  ```bash
  rustup target add wasm32-unknown-unknown
  ```
- **`wasm-pack`**：
  ```bash
  brew install wasm-pack
  # 或：cargo install wasm-pack
  ```
- **Node.js** 与 **pnpm**（推荐版本见 `mise.toml`）
- **Git**（推荐 **2.40+** 以完整支持无工作区历史改写）

### 安装依赖与运行

```bash
# 安装根目录与前端依赖
pnpm install
pnpm --dir web install

# 开发模式启动（自动编译 WASM dev 包 + Vite + Tauri）
pnpm dev

# 构建 macOS 生产安装包（.app / .dmg）
pnpm build
```

### 常用校验命令

`pnpm install` 会安装 Husky hooks：提交前检查类型和多语言文案，推送前检查
类型绑定、UI runner/fixture 并运行完整测试。GitHub 的 Checks 工作流在
Actions 页面手动触发，并在干净环境中构建 WASM。

```bash
pnpm test        # 运行 Rust workspace 测试与前端 Vitest 测试
pnpm typecheck   # 前端 TypeScript 类型检查
pnpm gen-types   # 重新生成 web/src/types/bindings.ts（tauri-specta 导出）
pnpm l10n-check  # 校验多语言文案键一致性
```

### 可选：安装 `rebased` 命令行启动器

```bash
bash scripts/install-cli.sh
# 默认软链到 ~/.local/bin/rebased（也可传入自定义目录参数）
```

## 参考与致谢

本项目深受以下开源项目启发，特此致谢：

- **[`vs-idea-gittool`](https://github.com/PGshen/vs-idea-gittool)**（Apache-2.0）—— 核心参考实现，提供了 IntelliJ Git 界面交互与三栏合并行为的设计蓝本。
- **[Rebased](https://github.com/detachhead/rebased)** —— 启发本项目定位的独立 IntelliJ 风格 Git 客户端。
- **[IntelliJ Platform](https://github.com/JetBrains/intellij-community)**（Apache-2.0）—— `web/public/icons/` 中的 `expui` 图标及 UI 术语（`GitBundle` / `VcsBundle`）来源。

## 开源许可

本项目采用 [Apache License, Version 2.0](./LICENSE) 开源许可。

第三方归属与图标版权声明请参见 [NOTICE](./NOTICE)。
