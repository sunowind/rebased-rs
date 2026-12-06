---
name: ui-audit
description: Proactive UI/UX design and experience audit for Rebased-rs (macOS high-density desktop Git client). Evaluates visual hierarchy, surface/token discipline, contrast, 8-state completeness, micro-interactions, keyboard ergonomics, worst-case data stress, and macOS native integration, producing a prioritized report without modifying code. Use when asked to audit, evaluate, critique, or review overall UI/UX quality. For post-edit regression gates use ui-verify; for fast screenshot bugfixes use ui-screenshot-fix.
license: Apache-2.0
allowed-tools: Read, Grep, Glob, Bash
---

# Rebased-rs UI/UX Audit

Proactive, read-only design engineering and UX evaluation protocol tailored for **Rebased-rs** (Tauri v2 + Preact + CodeMirror 6 + IntelliJ `expui` icons). Synthesizes **Vercel Web Interface Guidelines**, **Emil Kowalski's Design Engineering principles**, **Linear / JetBrains New UI developer-tool ergonomics**, and **Apple macOS HIG**.

> **Audit-only rule**: Do NOT edit source code during an audit. Produce evidence-backed, prioritized findings with exact `path:line` references so fixes can be planned or dispatched cleanly.

## Design Pillars (Evaluation Rubric)

1. **Structural Integrity & WIG Discipline**
   - **Token discipline**: Semantic CSS variables (`web/src/lib/base.css`) over hardcoded hex/px values; consistent `--z-*` layering (`--z-branches-popup < --z-modal < --z-menu < --z-tooltip < --z-toast`).
   - **8-state completeness**: Interactive controls and views handle `Default`, `Hover`, `Active`, `Focus`, `Disabled`, `Loading`, `Empty`, and `Error` cleanly.
   - **Accessibility**: Semantic `<button>` / ARIA roles, `aria-label` on icon-only buttons, visible `:focus-visible` rings, WCAG AA contrast (`>= 4.5:1` for primary/secondary text, `>= 3:1` for UI controls/borders) in both Light and Dark themes.
2. **Micro-Interactions & Craft (Design Engineering)**
   - **Surface over heavy borders**: Prefer 3-layer surface hierarchy (`--bg-chrome` / `--bg-canvas` / `--bg-elevated`) and subtle hairline borders over loud solid outlines.
   - **Motion budget**: Zero-lag response on high-frequency dev actions (commit switching, diff navigation, tree expand). Enter transitions `ease-out`, exit `ease-in`, `150–250ms` max, honoring `@media (prefers-reduced-motion: reduce)`.
   - **Tactile safety**: Guard destructive/slow Git ops (`Commit`, `Push`, `Force Push`, `Rebase`, `Reset`) with loading/disabled states to prevent double-submit; 1:1 clamped splitter dragging; popups/menus never clipped by viewport or obscured by modals.
3. **Developer-Tool Ergonomics (Linear / JetBrains New UI)**
   - **Canvas-first density**: Keep >=80% visual weight on work surfaces (Log graph/table, Diff, 3-way Merge, Changes tree). **Never apply marketing-web whitespace**—preserve high-density desktop ergonomics.
   - **Calm Tech color**: Neutral monochrome foundation; reserve saturated semantic colors strictly for Git states (`M`/`A`/`D`/`U`), refs/branches/tags, selection, and warnings/errors.
   - **Keyboard-first & state visibility**: Complete keyboard flows (`Cmd+F`, `Cmd+Enter`, `Esc`, arrow keys, Tab order); active repo, branch, identity/signing status, and async progress remain legible at a glance.
4. **macOS Native Integration (Apple HIG)**
   - **Overlay titlebar**: ~76px left traffic-light clearance in `TopToolbar`, unobstructed `data-tauri-drag-region` on empty chrome, buttons never swallowing drag intent unexpectedly.
   - **Flicker-free theming**: Initial HTML background and `color-scheme` on `<html>` match system/user theme across `main`, `diff-*`, and `merge-*` windows.
   - **Platform conventions**: Consistent `⌘`/`⌥`/`⇧` shortcut notation, unobtrusive scrollbars (`overscroll-behavior`), responsive clamping at minimum window size (`1024x680`).

## Audit Protocol

### Phase 1: Static Code, Token & Accessibility Scan
Inspect `web/src/**`, `web/*.html`, `src-tauri/tauri.conf.json`, and `src-tauri/src/windows.rs`:
1. **Token & color hygiene**: Flag hardcoded hex/rgba colors outside `base.css`/`cmTheme.ts`, undefined CSS variables, inconsistent spacing/radius/z-index, and Light/Dark contrast weak spots.
2. **A11y & keyboard gaps**: Scan for icon-only `<button>` missing `aria-label`/`title`, clickable `<div>`/`<span>` lacking keyboard handlers/roles, missing `:focus-visible`, or dialogs missing `Esc`/`Cmd+Enter` handling.
3. **8-state & resilience**: Check loading/disabled guards on async RPC triggers, empty-state guidance (`WelcomeView`, empty log/changes/stash/shelf/worktrees), and inline/scrollable error presentation.
4. **Motion & native config**: Check transition durations/easings, `prefers-reduced-motion`, `overscroll-behavior`, and multi-window theme/background initialization.
5. **Security & l10n baseline**: Verify zero `innerHTML`/`dangerouslySetInnerHTML`/`eval`, literal `t('...')` usage, and `node scripts/l10n-check.mjs`.

### Phase 2: Rendered Visual & Layout Inspection
Prefer a live Tauri dev window via `tauri-pilot` (`.agents/skills/tauri-pilot/SKILL.md`) when available; otherwise serve the built frontend (`pnpm --dir web build && pnpm --dir web exec vite preview --port 4173`) and inspect via `playwright-cli` (`--browser=webkit` preferred to match macOS `WKWebView`, fallback `chromium`).
- **Zero-setup sandbox (no host, no injection)**: the app ships a built-in `?mock=1` mode (`web/src/dev/mockTauri.ts`) that installs a full `window.__TAURI_INTERNALS__` stub — repositories, commit sidebar, ~64-commit log with graph lanes / ref pills / GPG badges, details panel, worktrees, file diffs — so every window renders populated data in a plain browser:
  - `http://localhost:4173/?mock=1` — main workbench (light/dark follow the system).
  - `http://localhost:4173/?mock=1&theme=dark` (or `&theme=light`) — force the theme for a side-by-side pass.
  - `http://localhost:4173/?mock=1&stress=1` — very long branch names, deep paths, long commit subjects (worst-case density).
  - `http://localhost:4173/diff.html?mock=1` — standalone multi-hunk diff viewer; add `&mode=blame` for the blame window.
  - `http://localhost:4173/merge.html?mock=1` — live 3-pane 3-way merge with auto-resolvable and conflicting chunks.
  - The same URLs work under `tauri dev` (`tauri://localhost/?mock=1`) but are unused there: the real runtime wins and the mock never installs.
- Test **both `1280x800` (default) and `1024x680` (minimum)** across **Light and Dark** themes.
- Run DOM geometry checks via `eval`:
  - Horizontal overflow (`scrollWidth > clientWidth`) on `documentElement` and key containers.
  - Truncated/crushed buttons (`width < 24` or clipped text) and clipped popups/menus.
  - Computed contrast sanity checks on primary/secondary text and ref pills.
  - Zero uncaught `pageerror` or unexpected `console.error`.
- Capture screenshots into a temporary directory and inspect them visually for alignment, hierarchy, spacing rhythm, icon crispness, and visual noise. Close all sessions (`close-all`) and clean up temp artifacts when done.

### Phase 3: Worst-Case & Interaction Stress Evaluation
Evaluate (via mock data or code trace) how the UI holds up under stress:
- Very long branch names (`feature/very-long-team-ticket-name-with-many-segments`), deep file paths, multiline commit subjects, and high counts (`9,999+` commits / changes).
- Narrow sidebar/window clamping (`1024x680`), zh-CN vs English label expansion, and rapid popup/modal layering (`Modal` + dropdown/context menu).
- Empty states (fresh repo, 0 changes, 0 stashes/shelves, detached HEAD) and error states (hook failure, network failure, merge conflict).

### Phase 4: Prioritized Audit Report
Deliver a structured, concise report with:
1. **Executive Scorecard** (1–5 rating per pillar + top 3 takeaways).
2. **Findings grouped by severity**:
   - **P0 — Broken / Blocking**: Layout overflow/clipping, unreadable contrast (<3:1), broken keyboard/drag/z-index, uncaught runtime errors.
   - **P1 — Noticeable UX Friction**: Missing states (loading/empty/disabled), weak hierarchy, inconsistent spacing/alignment, missing a11y labels/focus rings, rough macOS integration.
   - **P2 — Craft & Polish**: Micro-interaction tuning, token cleanup, subtle visual refinement, density/rhythm polish.
3. **Per-finding format**:
   - `[ID] [Dimension] Title — path:line`
   - **Evidence**: Observed behavior / screenshot or DOM measurement / code fact.
   - **Recommendation**: Concrete, minimal fix preserving desktop high-density ergonomics.
4. **Verification Scope**: Explicitly list which viewports, themes, entries (`/`, `/diff.html`, `/merge.html`), and native macOS checks were run vs. not run (e.g. WKWebView titlebar requires live app).
