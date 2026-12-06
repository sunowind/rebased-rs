---
name: ui-verify
description: Verify Rebased-rs UI changes across build gates, headless browser snapshots/DOM checks, and macOS WKWebView visual inspection. Use after editing anything in web/src/**, src-tauri/tauri.conf.json, or src-tauri/src/windows.rs, or when the user asks to verify or review UI changes. Do not use for pure Rust backend logic changes with no UI impact.
license: Apache-2.0
allowed-tools: Read, Grep, Glob, Bash
---

# Rebased-rs UI Verify

Project-specific verification loop combining build gates, DOM/screenshot checks (`playwright-cli`), desktop UI baseline checks, and real macOS window checks (`tauri-pilot` or `screencapture`). For rapid screenshot-driven bugfixes during active iteration, use `ui-screenshot-fix` first and run this skill as the full pre-commit / post-feature gate.

## 1. Static & Security Gates (Always Run First)

Run from the repository root after the last edit:

```bash
pnpm --dir web typecheck
pnpm --dir web build
node scripts/l10n-check.mjs
```

If `src-tauri/tauri.conf.json`, `src-tauri/capabilities/*`, or `src-tauri/src/windows.rs` changed, also run:

```bash
cargo check --workspace --all-targets
cargo test -p rebased-rs
```

Security baseline: verify zero `innerHTML`, `outerHTML`, `dangerouslySetInnerHTML`, `document.write`, `eval`, or `new Function` in `web/src/**`, and never hand-edit `web/src/types/generated.ts`.

## 2. Headless DOM & Screenshot Check (`playwright-cli`)

Read `.agents/skills/playwright-cli/SKILL.md` for CLI syntax (`npx @playwright/cli` if not installed globally). Use `--browser=webkit` (closest to macOS `WKWebView`) or `chrome` against `pnpm --dir web exec vite preview --port 4173`.

Important project facts:
- Three HTML entries exist: `/` (`index.html`), `/diff.html`, and `/merge.html` (needs `?session=<id>` or mock).
- Outside Tauri, `web/src/lib/rpc.ts` checks `'__TAURI_INTERNALS__' in window`; without a mock, RPC calls reject with `BrowserPreviewError` and render the welcome/fallback shell. Inject a minimal `window.__TAURI_INTERNALS__` stub via `run-code` / `addInitScript` when exercising populated views (`LogTabView`, `CommitSidebar`, modals, `DiffViewer`).

Required checks across **both `1024x680` (minimum window) and `1280x800`**, and **Light + Dark** (`set-color-scheme light` / `dark`):
1. `snapshot` + DOM geometry check via `eval`: zero horizontal overflow (`document.documentElement.scrollWidth <= document.documentElement.clientWidth`), no clipped popups/menus/dialogs (`BranchesPopup`, `ModalHost`, context menus).
2. `console` error check: zero uncaught `pageerror` or unexpected `console.error`.
3. `screenshot`: capture before/after PNGs into a temporary directory and **read the images directly** to inspect alignment, spacing, contrast, and text truncation. Close sessions (`close-all`) when done.

## 3. Desktop UI & Accessibility Baseline

On touched `web/src/**` files, verify Rebased-rs desktop standards (keep high-density macOS / IntelliJ desktop ergonomics — do not introduce marketing-web spacing):
- **Contrast & Surface Hierarchy**: Primary/secondary text, branch pills, status colors, and selected rows remain clearly readable in both Light and Dark themes.
- **Keyboard & Focus**: Interactive controls use semantic elements (`<button>` / proper ARIA roles), visible `:focus-visible` rings, and working `Esc` / `Cmd+Enter` / arrow navigation without focus traps leaking.
- **Responsive Clamping & Motion**: No clipped icons/buttons at `1024x680`, splitters stay clamped within viewport bounds, and animations respect `prefers-reduced-motion: reduce`.

## 4. Real macOS `WKWebView` Check

Browser engines cannot verify macOS native chrome. For changes touching titlebar/toolbar, scrollbars, fonts, system theme sync, or multi-window behavior (`main`, `diff-*`, `merge-*`):
- Run live dev (`pnpm --dir web dev` + `cargo run -p rebased-rs`) or standalone static (`pnpm --dir web build && cargo run -p rebased-rs --features tauri/custom-protocol`), or open `Rebased.app` via `rebased .`.
- Inspect via `tauri-pilot` (`.agents/skills/tauri-pilot/SKILL.md`, requires debug-only `tauri-plugin-pilot` + `tauri-pilot-cli`) or ask the user for a screenshot / run `/usr/sbin/screencapture` if screen-recording permission is granted.
- Confirm: left ~76px traffic-light clearance in `TopToolbar`, draggable empty titlebar regions, 3-pane `Merge` divider alignment, and `Esc` / `Cmd+Enter` / `Cmd+F` keyboard flows.

Report verified checks, exact commands/viewports tested, and any unverified native aspects clearly.
