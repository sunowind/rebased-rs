---
name: ui-screenshot-fix
description: Diagnose and fix Rebased-rs problems illustrated by screenshots. First distinguish incorrect behavior from visual defects, then iterate on the affected path; use ui-verify for final acceptance.
license: Apache-2.0
allowed-tools: Read, Grep, Glob, Edit, Write, Bash
---

# Rebased-rs Screenshot Fix Loop

## 1. Establish what should happen

Translate the image and report into an entry point, action, expected result, and observed result. Classify the issue before editing:

- **Behavior or data:** wrong repo/branch/path, an apparently inert control, stale state, incorrect result, or a close/save problem. Trace the control to its frontend handler and through the host or Git if needed. A cosmetic patch can hide the defect without fixing it.
- **Visual or interaction:** clipping, narrow-window layout, themes, focus, z-index, or native drag regions. Identify the affected viewport, theme, and window; a screenshot alone does not establish cause.
- **Uncertain:** get a small reproduction or inspect the most likely boundary before changing either layer.

## 2. Find the smallest fix

| Surface | Start here |
|---|---|
| Top bar, repo tabs, sidebar resizing | `web/src/shell/TopToolbar.tsx`, `web/src/shell/App.tsx`, `web/src/shell/shell.css` |
| Commit, Shelf, Stash | `web/src/commit/commitTab.tsx`, `web/src/commit/commitPanel.tsx`, `web/src/commit/shelfTab.tsx`, `web/src/commit/stashTab.tsx` |
| Log, branch menus and commit details | `web/src/log/LogTabView.tsx`, `web/src/log/menus.ts`, `web/src/log/changes.tsx`, `web/src/shell/BranchesPopup.tsx` |
| Diff, Blame, Merge and native window lifecycle | `web/src/diff/DiffViewer.tsx`, `web/src/diff/main.tsx`, `web/src/merge/main.tsx`, `src-tauri/src/windows.rs` |
| Shared menu, modal and theme surfaces | `web/src/lib/base.css`, `web/src/lib/menu.tsx`, `web/src/shell/ModalHost.tsx` |

Reproduce the reported path, fix only related files, and repeat the same check. For layout, inspect the affected container before changing global sizes or stacking; for native drag, trace the drag region and capabilities together. Compare before/after in the same window and state when a visual change needs that evidence.

## 3. Handoff

Use [ui-verify](../ui-verify/SKILL.md) for final gates and safe runtime selection. Report the cause, the actual check and result, and any part not verified. Say HMR applied only if observed; tell the user to restart or rebuild when native changes require it.
