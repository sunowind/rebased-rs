# Changelog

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
