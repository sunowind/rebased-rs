# Changelog

## v0.3.5

This release adds an experimental Windows packaging path alongside the existing Apple Silicon macOS release. It also includes improved English and Chinese download instructions and clearer guidance for isolated desktop UI testing.

### Downloads

- **Apple Silicon macOS:** Download `Rebased_0.3.5_aarch64.dmg` and its `.sha256` file. From the download directory, run `shasum -a 256 -c Rebased_0.3.5_aarch64.dmg.sha256`. The app is ad-hoc signed, without Developer ID signing or Apple notarization.
- **Windows x64 (experimental, if available):** Download `Rebased_0.3.5_x64-experimental-setup.exe` and its `.sha256` file. Compare the published hash to `(Get-FileHash .\Rebased_0.3.5_x64-experimental-setup.exe -Algorithm SHA256).Hash` in PowerShell. The installer is unsigned. Only packaging is verified; installation, app launch and Git workflows have not been tested. An absent asset means no Windows installer is available for this release.
- No Linux or Intel macOS installer is provided.

### 中文摘要

- 新增 Windows x64 实验版打包；Windows 任务失败不会阻塞 macOS 发布草稿。
- 更新中英文下载说明，并简化 Rebased 的隔离 UI 测试指引。
- Apple Silicon Mac 使用 DMG，未经 Apple 公证。Windows 安装包如有提供，为未签名实验版，仅验证打包，未验证安装、启动和 Git 操作。请核对对应的 SHA-256 文件。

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
