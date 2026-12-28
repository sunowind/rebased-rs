# Changelog

## v0.3.12

- Hardened Git argument validation, Tauri capabilities, host lifecycle handling, error feedback, and UI/shell modularity (eliminating host `eval` and calling typed IPC handlers directly).
- Scoped shared and feature CSS classes with module prefixes, clarified Fetch All, pruned unused code/dependencies/l10n entries, tightened security/clippy gates, and aligned UI test scenarios.

**Download** — Apple Silicon macOS only. The DMG is ad-hoc signed and not notarized. Run `shasum -a 256 -c Rebased_0.3.12_aarch64.dmg.sha256` alongside the DMG.

### 中文摘要

- 加固 Git 参数校验、Tauri capabilities、宿主生命周期、错误反馈与前后端模块化（移除宿主 `eval` 并统一直接调用强类型 IPC handler）。
- 为共享与功能模块 CSS 类名添加前缀作用域，明确 Fetch All 语义，清理未使用代码/依赖/多语言词条，收紧安全与 clippy 门禁，并对齐 UI 测试场景。
- 仅支持 Apple Silicon macOS，使用临时签名，未经 Apple 公证。请用随附的 SHA-256 文件校验。

## v0.3.11

- Dev builds now skip debuginfo for third-party dependencies while keeping it for workspace crates, and use `codegen-units = 64` for `rebased-rs` to reduce incremental rebuild overhead.
- Split diff filename and full-path checks in the UI test suite.

**Download** — Apple Silicon macOS only. The DMG is ad-hoc signed and not notarized. Run `shasum -a 256 -c Rebased_0.3.11_aarch64.dmg.sha256` alongside the DMG.

### 中文摘要

- 开发构建跳过第三方依赖的 debuginfo，保留工作区 crate 的完整 debuginfo，并为 `rebased-rs` 设置 `codegen-units = 64`，降低增量重编开销。
- UI 测试拆分校验 diff 文件名和完整路径。
- 仅支持 Apple Silicon macOS，使用临时签名，未经 Apple 公证。请用随附的 SHA-256 文件校验。

## v0.3.10

- Release builds now wait for the newest matching Checks run and stop early on failure or cancellation. CI checks version consistency before building. Local `pnpm test` uses the committed Rust lockfile.
- Upgrading from v0.3.7 includes the command line installer, language settings, Git Log path picker, draggable tabs and faster repeat builds.

**Download** — Apple Silicon macOS only. The DMG is ad-hoc signed and not notarized. Run `shasum -a 256 -c Rebased_0.3.10_aarch64.dmg.sha256` alongside the DMG.

### 中文摘要

- 发版依据同一提交最新的 Checks 结果，失败或取消时提前退出。CI 提前检查版本一致性，本地 `pnpm test` 使用已提交的 Cargo.lock。
- 从 v0.3.7 升级还可获得命令行安装、语言设置、Git Log 路径选择、标签页拖拽和重复构建加速。
- 仅支持 Apple Silicon macOS，使用临时签名，未经 Apple 公证。请用随附的 SHA-256 文件校验。

## v0.3.9

- Local macOS builds reuse unchanged web assets and license notices. Run `pnpm build:app` to build the signed app without creating a disk image.
- CI runs independent checks in parallel. Two repository skills cover Tauri IPC and macOS packaging.
- Upgrading from 0.3.7 also brings the command line installer, language settings, Git Log path picker and draggable tabs.

**Download** — Apple Silicon macOS only. The DMG is ad-hoc signed and not notarized. Verify it with `shasum -a 256 -c Rebased_0.3.9_aarch64.dmg.sha256`.

### 中文摘要

- macOS 重复打包时复用内容未变的前端资源和许可清单。运行 `pnpm build:app` 可直接构建签名应用，跳过磁盘镜像制作。
- CI 并行运行独立检查，仓库新增 Tauri IPC 和 macOS 打包两项技能。
- 从 0.3.7 升级还可获得命令行安装、语言设置、Git Log 路径选择和标签页拖拽功能。
- 仅提供 Apple Silicon macOS 版 DMG。安装包使用临时签名，未经 Apple 公证，请用随附的 SHA-256 文件校验。

## v0.3.8

- **Command line tool:** Added **Rebased → Install Command Line…** to the macOS app menu. It installs the `rebased` launcher to `~/.local/bin/rebased` without `sudo`, refuses to overwrite unrelated files, and reports whether `~/.local/bin` is already on your `PATH`.
- **Language:** Added a **Language** selector in Settings (Follow system, English, Simplified Chinese) that applies immediately to the workspace.
- **Git Log & tabs:** Added a **Select in Tree…** path picker in the Log filter bar and drag-to-reorder support for open tabs.

**Download:** Apple Silicon macOS only. The DMG is ad-hoc signed and not notarized. Verify it with `shasum -a 256 -c Rebased_0.3.8_aarch64.dmg.sha256`.

### 中文摘要

- 在左上角 **Rebased** 菜单中新增 **Install Command Line…**，无需 `sudo` 即可将 `rebased` 启动脚本安装到 `~/.local/bin/rebased`，不会覆盖无关文件，并会提示 `~/.local/bin` 是否已加入 `PATH`。
- 设置中新增语言切换（跟随系统 / 英语 / 简体中文），更改后立即生效。
- Git Log 筛选栏新增「在树中选择…」路径选择器，并支持标签页拖拽排序。
- 仅提供 Apple Silicon macOS 版 DMG。安装包未经 Apple 公证，可用随附的 SHA-256 文件校验。

## v0.3.7

- **Branch picker:** The search bar, rows, and scrollbar now resize with the popup. Widening it shows more of long branch names instead of leaving blank space on the right.
- **Git Log:** The Chinese label in the collapsed Branches sidebar now reads upright from top to bottom. The English label is unchanged.

**Download:** Apple Silicon macOS only. The DMG is ad-hoc signed and not notarized. Verify it with `shasum -a 256 -c Rebased_0.3.7_aarch64.dmg.sha256`.

### 中文摘要

- 拖宽分支弹窗时，搜索栏、列表和滚动条同步调整，不再在右侧留出一块空白。长分支名能显示得更完整。
- Git Log 折叠侧栏中的「分支」改为正向竖排，英文显示不变。
- 仅提供 Apple Silicon macOS 版 DMG。安装包未经 Apple 公证，可用随附的 SHA-256 文件校验。

## v0.3.6

- **Branch comparisons:** Git Log now shows only commits in the selected branch that are not in the comparison branch. Path filters narrow those results without changing the comparison or affecting another tab.
- **Path filters:** File and folder pickers start in the repository for the current Log. Cancel keeps the current filter; clearing it restores the original results.
- **Branch picker:** Resize the popup horizontally to read long branch names. Rebased remembers the width.

**Download:** Apple Silicon macOS only. The DMG is ad-hoc signed and not notarized. Verify it with `shasum -a 256 -c Rebased_0.3.6_aarch64.dmg.sha256`.

### 中文摘要

- 分支对比只显示当前比较方向的独有提交。路径筛选不会改变对比范围，也不会影响其他标签页。
- 文件和文件夹选择器从当前 Log 的仓库打开。取消保留筛选，清除恢复原结果。
- 分支弹窗支持横向拖宽，记住上次宽度，方便辨认长分支名。
- 仅提供 Apple Silicon macOS 版 DMG，未经 Apple 公证。请核对随附的 SHA-256 文件。

## v0.3.5

Updated English and Chinese download instructions and clarified the isolated desktop UI testing guide.

### Downloads

- **Apple Silicon macOS:** Download `Rebased_0.3.5_aarch64.dmg` and its `.sha256` file. From the download directory, run `shasum -a 256 -c Rebased_0.3.5_aarch64.dmg.sha256`. The app is ad-hoc signed, without Developer ID signing or Apple notarization.
- Apple Silicon macOS is the only supported download.

### 中文摘要

- 更新中英文下载说明，并简化 Rebased 的隔离 UI 测试指引。
- Apple Silicon Mac 使用 DMG，未经 Apple 公证。请核对对应的 SHA-256 文件。

## v0.3.4

A stability and usability update for Apple Silicon Macs. Includes the fixes documented under [v0.3.3](#v033) and [v0.3.2](#v032).

- **Safer Worktrees:** Removing a linked worktree now refuses to delete Git-ignored files and offers to reopen the exact worktree.
- **Clearer Git targets:** Multi-repository Push previews distinguish excluded repositories. Rebase shows the repository, source branch, upstream and new base before it runs.
- **Log and layout:** Both Refresh buttons report failures without clearing existing rows or the selected commit. The inspector moves below the log in narrow windows.
- **Stash and Merge:** Stash restore actions stay together in narrow sidebars. Merge controls distinguish applying one conflict chunk from replacing the entire result.

**Download:** Apple Silicon macOS only. The app is ad-hoc signed, without Developer ID signing or Apple notarization. Download both assets and run `shasum -a 256 -c Rebased_0.3.4_aarch64.dmg.sha256` from the download directory. macOS Gatekeeper may still warn about or block a downloaded app that is not notarized.

### 中文摘要

- 移除 Worktree 前检查 Git 忽略的文件，发现后拒绝删除，并提供打开对应 Worktree 的入口。
- 多仓 Push 预览明确区分未选中的仓库；Rebase 确认前展示完整的源分支、上游和新基点。
- Log 两处刷新失败均有提示，保留已有列表和选中项；窄窗时详情移到日志下方。
- 窄侧栏的 Stash 恢复按钮不拆开；Merge 区分处理单个冲突块和替换整个结果。

仅适用于 Apple Silicon Mac。安装包使用 ad-hoc 签名，未经 Apple 公证；请同时下载校验文件并核对 SHA-256。

## v0.3.3

This release replaces the v0.3.2 draft and includes its [stability improvements](#v032).

- Fixed incomplete macOS app signing. The complete app bundle is now ad-hoc signed before packaging.
- Release builds verify the app's signature from the final disk image before uploading it.

**Download:** Apple Silicon macOS only. The app is ad-hoc signed, without Developer ID signing or Apple notarization. Verify the download with `shasum -a 256 -c Rebased_0.3.3_aarch64.dmg.sha256`.

### 中文摘要

本版本替代 v0.3.2 草稿，包含该版本的多仓库、Diff、Merge 和 Git 操作修复。完整 App 在打包前进行 ad-hoc 签名，发布时从最终 DMG 验证签名。只支持 Apple Silicon Mac，没有 Developer ID 签名或 Apple 公证。请同时下载校验文件并核对 SHA-256。

## v0.3.2

A stability update for working across repositories and reviewing or resolving Git changes.

- **Multi-repo workspaces:** File → Open Repository now selects the same repository in the interface and Git backend. Commit, Shelf and Stash stay scoped to their repository.
- **Diff and Merge:** Preview untracked files without staging them. Preserve unsaved file and Merge edits behind a confirmation, and restore saved drafts when reopening an ordinary Git merge.
- **Safer Git operations:** Check the reviewed repository, branch or files before applying changes. Shelf validates which files a patch would touch before applying the selection.
- **Reliability:** Added automated regression coverage for multi-repo, Git and window workflows, and added frontend formatting and lint checks to CI.

**Download:** Apple Silicon macOS only. The DMG is unsigned and not notarized. Download the adjacent checksum file and verify it with `shasum -a 256 -c Rebased_0.3.2_aarch64.dmg.sha256` before installing.

### 中文摘要

- **多仓库：**通过 File 菜单打开仓库后，界面选中的仓库与后端当前仓一致；提交、搁置和储藏按仓库隔离。
- **差异与合并：**不暂存也能预览未跟踪文件。关闭时保护未保存的文件和合并结果；重新打开普通 Git 合并时可恢复已保存的草稿。
- **操作安全：**Git 操作核对目标仓库、分支或文件；应用搁置补丁之前会校验它实际修改的是哪些文件。
- **回归验证：**补充多仓库、Git 和窗口流程的自动化用例，并将前端格式和 lint 检查接入 CI。

安装包仅支持 Apple Silicon Mac，未签名、未经 Apple 公证。请同时下载校验文件，安装前用上方命令核对 SHA-256。
