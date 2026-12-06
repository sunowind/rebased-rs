---
name: ui-screenshot-fix
description: Fast screenshot-driven UI bugfix loop for Rebased-rs. Use when the user uploads screenshots or annotated images pointing out visual, layout, responsive, z-index, theme, or native window interaction bugs (e.g., clipping, truncation, broken dragging, overlapping menus) and wants rapid fixes and verification. For full post-feature verification gates, use ui-verify.
license: Apache-2.0
allowed-tools: Read, Grep, Glob, Edit, Write, Bash
---

# Rebased-rs UI Screenshot Fix Loop

Fast, low-latency workflow for turning user screenshots into verified UI fixes with minimal exploration and fast user feedback.

## 1. Map Visual Region → Source Files (Skip Broad Exploration)

Read the relevant 2–3 files in parallel before editing:

| Visual Area in Screenshot | Primary Files |
|---|---|
| Top bar / traffic lights / window dragging / repo tabs / branch pill | `web/src/shell/TopToolbar.tsx`, `web/src/shell/shell.css`, `src-tauri/capabilities/default.json`, `src-tauri/tauri.conf.json` |
| Left sidebar width / resizer / tool-window switcher / console splitter | `web/src/shell/App.tsx`, `web/src/shell/shell.css` |
| Commit sidebar (Changes tree, toolbar icons, Amend row, Commit buttons) | `web/src/commit/commitTab.tsx`, `web/src/commit/commitPanel.tsx`, `web/src/commit/commit.css` |
| Shelf / Stash / Branches popup | `web/src/commit/shelfTab.tsx`, `web/src/commit/stashTab.tsx`, `web/src/shell/BranchesPopup.tsx`, `web/src/commit/branchesPopupContent.tsx` |
| Log filter bar / search box / graph / commit table / right details pane | `web/src/log/filterBar.tsx`, `web/src/log/table.tsx`, `web/src/log/LogTabView.tsx`, `web/src/log/log.css` |
| Diff viewer / Blame view | `web/src/diff/DiffViewer.tsx`, `web/src/diff/BlameView.tsx`, `web/src/diff/diff.css`, `web/src/diff/cmTheme.ts` |
| 3-way Merge window | `web/src/merge/main.tsx`, `web/src/merge/controller.ts`, `web/src/merge/merge.css`, `src-tauri/src/windows.rs` |
| Modals / context menus / tooltips / z-index / theme tokens | `web/src/lib/base.css`, `web/src/lib/theme.ts`, `web/src/lib/components.tsx`, `web/src/lib/menu.tsx`, `web/src/shell/ModalHost.tsx` |

## 2. Common Symptom Checklist

- **Window cannot be dragged by empty titlebar area**: Check `data-tauri-drag-region` on the empty region AND verify `src-tauri/capabilities/default.json` includes `"core:window:allow-start-dragging"` (and `"core:window:allow-toggle-maximize"` for double-click).
- **Toolbar icons or buttons clipped / crushed into `C...` on narrow panels**: Prefer `flex-wrap: wrap` + `height: auto; min-height: ...` on compact toolbars and button rows; keep primary buttons `flex: 0 0 auto; max-width: 100%` instead of shrinking to illegible single characters.
- **Flex label + trailing icon (chevron) loses icon when truncated**: Wrap only the text in an inner `<span class="...-label">` with `min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap`, and keep the icon `flex: none`.
- **Sidebar / split panel squeezes main workspace on small windows (`1024x680`)**: Cap fixed pixel sidebars with responsive CSS bounds (e.g. `max-width: min(480px, 40vw)`) and clamp splitter drag handlers against `window.innerWidth`.
- **Popup / menu hidden behind modal**: Enforce the `base.css` z-index ladder (`--z-branches-popup < --z-modal < --z-menu < --z-tooltip < --z-toast`).
- **Safety & l10n redlines**: Never introduce `innerHTML`/`dangerouslySetInnerHTML`, never hand-edit `web/src/types/generated.ts`, and keep all new UI text in literal `t('...')` synced with `web/l10n/bundle.l10n.zh-cn.json`.

## 3. Fast Verification Split (Iterate Fast, Gate Before Commit)

Choose the verification tier based on what changed:

### Tier A — Pure `web/src/**` (CSS / TSX layout tweaks during live iteration)
1. Run fast typecheck only:
   ```bash
   pnpm --dir web typecheck
   ```
2. If the user is running `pnpm tauri dev`, Vite HMR applies immediately — tell the user explicitly: **「仅改动前端，HMR 已热更新生效，可直接看当前窗口验证」**.
3. **Default live verification via `tauri-pilot`** (`.agents/skills/tauri-pilot/SKILL.md`): run `tauri-pilot ping` against the running dev window, verify zero overflow (`tauri-pilot eval -` checking `scrollWidth <= clientWidth` on touched containers), check `tauri-pilot logs --level error`, and capture `tauri-pilot screenshot /tmp/ui-fix.png` to visually self-verify before replying.

### Tier B — Touched `src-tauri/**` (`capabilities/`, `tauri.conf.json`, `windows.rs`)
1. Run:
   ```bash
   pnpm --dir web typecheck
   cargo check --manifest-path src-tauri/Cargo.toml
   ```
2. Tell the user explicitly: **「改动涉及 Tauri 原生配置/权限，需重启 `pnpm tauri dev`（或重新打包）后生效」**.

### Tier C — Before Commit / Final Hand-off
Run the full static gate from `ui-verify`:
```bash
pnpm --dir web typecheck && pnpm --dir web build && node scripts/l10n-check.mjs
```
(Add `cargo check --manifest-path src-tauri/Cargo.toml` if `src-tauri/**` was modified.)

## 4. Response Format

Keep replies short and actionable:
1. **Root cause & fix** per numbered screenshot issue, with clickable `file://` links.
2. **How to verify right now**: explicitly state `HMR live` vs `restart tauri dev`.
3. **Checks run**: concise pass/fail summary.
