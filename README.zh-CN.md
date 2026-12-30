# Rebased-rs

[![Checks](https://github.com/sunowind/rebased-rs/actions/workflows/checks.yml/badge.svg)](https://github.com/sunowind/rebased-rs/actions/workflows/checks.yml)
[![Release](https://img.shields.io/github/v/release/sunowind/rebased-rs)](https://github.com/sunowind/rebased-rs/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE) · [English](README.md)

Rebased 是一款独立的 macOS Git 客户端，借鉴 IntelliJ IDEA 的 Git 工具。无需打开 IDE，就能查看差异、选择文件提交和浏览分支历史。

**[下载最新版（Apple Silicon）](https://github.com/sunowind/rebased-rs/releases/latest)**

![示例仓库中勾选的修改、分支图和提交详情](.github/assets/rebased.png)

## 日常使用

- **查看改动。** 从提交图追踪分支，在标签页打开 Diff，也能查看文件历史和逐行归属。
- **只提交想提交的文件。** 勾选要提交的改动，用变更列表整理工作，或用 Shelf 和 Git stash 留待之后处理。
- **管理分支与解决冲突。** 切换工作树、更新分支、推送标签、用交互式变基整理提交，或在三栏编辑器中解决冲突。

按 **⌘P** 浏览文件，按 **⇧⌘P** 查找命令。

## 下载与安装

Rebased 仅支持 Apple Silicon Mac，需要安装 Git。可运行 `xcode-select --install` 安装命令行工具。编辑提交历史时建议使用 Git 2.40 或更高版本。

### 通过 Homebrew 安装

```sh
brew install --cask sunowind/tap/rebased
```

以后可用 `brew upgrade --cask sunowind/tap/rebased` 升级。

### 手动安装 DMG

1. 从[最新正式版](https://github.com/sunowind/rebased-rs/releases/latest)下载 Apple Silicon 版 DMG 及配套的 `.sha256` 文件。将两个文件放在同一目录，把命令中的 `VERSION` 换成下载的版本号，再运行：

   ```sh
   shasum -a 256 -c Rebased_VERSION_aarch64.dmg.sha256
   ```

2. 打开 DMG，将 Rebased 拖入「应用程序」。

### 首次启动

安装包使用 **ad-hoc 签名**，没有 Developer ID 签名或 Apple 公证，Gatekeeper 可能阻止首次启动。确认来源可信并完成校验后，可按 [Apple 指引](https://support.apple.com/zh-cn/102445) 在「系统设置 → 隐私与安全性」中选择「仍要打开」。如果校验失败或系统报告恶意软件，请停止安装。

## 常见问题

<details>
<summary>为什么有些冲突打不开三栏合并编辑器？</summary>

在普通 Git 合并中，如果无法验证工作区内容（例如文件被外部编辑，或 Git 没有生成 `AUTO_MERGE` 快照），Rebased 不会用索引中的版本覆盖它。文件保持原样。请在外部编辑器完成解决，只暂存该文件，再选择**继续合并**。

</details>

## 项目状态

Rebased-rs 是作者日常使用的个人 macOS Git 客户端，目前处于**维护模式**。新功能按实际使用需求添加，没有固定发布计划。

## 在 macOS 上开发

准备好 Xcode 命令行工具、通过 rustup 安装的稳定版 Rust、Python 3.11+、wasm-pack，以及 [mise.toml](mise.toml) 指定的 Node.js 和 pnpm。

```sh
rustup toolchain install --no-self-update
pnpm install --frozen-lockfile
pnpm --dir web install --frozen-lockfile --ignore-scripts
pnpm dev
```

<details>
<summary>运行本地检查</summary>

在根目录运行 `pnpm install` 会启用 Husky。首次检查类型前先构建 WASM。提交前，Husky 根据暂存路径选择 Rust 格式、TypeScript 类型和翻译检查，选中的检查会读取工作区。未暂存的改动也可能阻止提交，钩子不会改写文件或暂存区。推送时不运行本地检查。

向 main 推送代码、向 main 提交 PR 或手动触发 [Checks](.github/workflows/checks.yml) 时，CI 会构建生产版前端、检查格式、lint 和类型绑定是否有差异，并运行两项 Python 测试工具自测以及完整的 Rust 和前端测试。两项 Python 自测不会启动桌面应用；实际原生验收见[桌面测试指南](tests/ui/README.md)。标签构建由 Tauri 在打包 DMG 时调用 Vite。可在本地运行以下检查。

```sh
cargo fmt --all -- --check
pnpm --dir web format:check
pnpm --dir web lint
pnpm --dir web build
pnpm typecheck
pnpm l10n-check
python3 scripts/test_ui_fixture.py && python3 scripts/test_ui_runner.py
unset REBASED_TYPES_WRITE
cargo test --locked --workspace  # 包含类型绑定差异检查
pnpm --dir web test
cargo clippy --locked --workspace --all-targets
git diff --exit-code -- Cargo.lock pnpm-lock.yaml web/pnpm-lock.yaml
```

</details>

<details>
<summary>打包 DMG 或安装命令行启动器</summary>

本地只需验证签名后的应用时，运行 `pnpm build:app`，直接生成 `target/aarch64-apple-darwin/release/bundle/macos/Rebased.app`，跳过制作磁盘镜像。

运行 `pnpm build`，ARM64 DMG 会生成到 `target/aarch64-apple-darwin/release/bundle/dmg/`。用以下命令验证当前版本的 DMG 并生成校验文件：

```sh
bash scripts/verify-dmg.sh "$(node -p "require('./package.json').version")"
```

验证脚本会把应用复制到临时目录，检查签名和架构，不启动桌面界面。需要用 `rebased .` 打开仓库时，可以运行 `bash scripts/install-cli.sh` 安装启动器。

推送版本标签后，工作流通过验证才会生成发布**草稿**。正式发布前需确认安装体验和核心 Git 操作。打包前会等待标签对应提交在 main 上通过 Checks，不会重复跑测试。若路径过滤跳过了 Checks，请在 main 仍指向该提交时手动运行 Checks。 若最新匹配的 Checks 失败或被取消，重新运行并通过后再重试 Release。可用 `bash scripts/test-release-checks.sh` 离线测试发布条件（需要 jq）。

</details>

<details>
<summary>架构与生成类型绑定</summary>

Tauri 2 桌面外壳承载 Preact、TypeScript 和 CodeMirror 界面。Rust 负责运行 Git、监听仓库和存储本地状态。原生端与 WebAssembly 共用 Rust 合并算法。修改 Rust 命令、事件或共享类型后运行 `pnpm gen-types`。

</details>

## 致谢与许可

工作流、部分界面代码和合并算法改编自 [IdeaGitTool](https://github.com/PGshen/vs-idea-gittool)。独立客户端的设计受 [Rebased](https://github.com/DetachHead/rebased) 启发。[IntelliJ Platform](https://github.com/JetBrains/intellij-community) 提供了 expui 图标及 GitBundle、VcsBundle 中的术语。

[Apache-2.0](LICENSE) · [上游声明](NOTICE)。安装包中的依赖许可位于 `Rebased.app/Contents/Resources/THIRD-PARTY.txt`。
