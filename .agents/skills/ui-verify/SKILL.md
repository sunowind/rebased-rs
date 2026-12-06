---
name: ui-verify
description: Verify Rebased-rs UI changes across build gates, desktop UI baseline checks, and macOS WKWebView inspection via tauri-pilot. Use after editing anything in web/src/**, src-tauri/tauri.conf.json, or src-tauri/src/windows.rs, or when the user asks to verify or review UI changes. Do not use for pure Rust backend logic changes with no UI impact.
license: Apache-2.0
allowed-tools: Read, Grep, Glob, Bash
---

# Rebased-rs UI Verify

Project-specific verification loop combining build gates, desktop UI baseline checks, and live macOS `WKWebView` inspection via `tauri-pilot` (`.agents/skills/tauri-pilot/SKILL.md`, with `/usr/sbin/screencapture` as native fallback). For rapid screenshot-driven bugfixes during active iteration, use `ui-screenshot-fix` first and run this skill as the full pre-commit / post-feature gate.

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

Security & CSS baseline: verify zero `innerHTML`, `outerHTML`, `dangerouslySetInnerHTML`, `document.write`, `eval`, or `new Function` in `web/src/**`, never hand-edit `web/src/types/generated.ts`, and check touched CSS for bare unprefixed global class names (e.g. `.left`, `.right`, `.header`, `.title`) that could collide across modules.

## 2. Live `WKWebView` DOM & Screenshot Check (`tauri-pilot`, Default)

Read `.agents/skills/tauri-pilot/SKILL.md` for CLI syntax. Default to `tauri-pilot` against a running Tauri dev/debug app (`pnpm tauri dev`, or `pnpm --dir web dev` + `cargo run -p rebased-rs`):

1. **Connect & enumerate windows**:
   - Run `tauri-pilot ping` and `tauri-pilot windows` to inspect `main` plus any open `diff-*` / `merge-*` windows (use `--window <label>` to target secondary windows).
   - If no running Tauri instance is reachable, note that live `tauri-pilot` checks were not run and ask the user to start `pnpm tauri dev` (or fall back to `/usr/sbin/screencapture` only for static visual confirmation if a window is open).
2. **Interactive & DOM geometry checks**:
   - `tauri-pilot snapshot -i` to verify interactive elements, roles, and accessible labels.
   - `tauri-pilot eval - <<'EOF'` to verify zero horizontal overflow (`document.documentElement.scrollWidth <= document.documentElement.clientWidth`), no crushed buttons (`width < 24` when visible), and no clipped popups/menus/dialogs (`BranchesPopup`, `ModalHost`, context menus).
   - Trigger touched buttons/actions end-to-end (e.g. modal open/submit/close, tab switch, popup menu) to confirm interactive wiring works rather than inspecting static DOM alone.
3. **Runtime error check**:
   - `tauri-pilot logs --level error` to verify zero uncaught JS/console errors after exercising touched flows.
4. **Visual screenshot check**:
   - `tauri-pilot screenshot /tmp/ui-verify-main.png` (and per-window / Light & Dark / narrow `1024x680` vs default `1280x800` when layout changed), then **read the PNG directly** to inspect alignment, spacing, contrast, and text truncation. Clean up temp screenshots when done.
5. **macOS native chrome & multi-window checks**:
   - Confirm left ~76px traffic-light clearance in `TopToolbar`, draggable empty `data-tauri-drag-region` titlebar areas, 3-pane `Merge` divider alignment, and `Esc` / `Cmd+Enter` / `Cmd+F` keyboard flows.

## 3. Desktop UI & Accessibility Baseline

On touched `web/src/**` files, verify Rebased-rs desktop standards (keep high-density macOS / IntelliJ desktop ergonomics — do not introduce marketing-web spacing):
- **Contrast & Surface Hierarchy**: Primary/secondary text, branch pills, status colors, and selected rows remain clearly readable in both Light and Dark themes.
- **Keyboard & Focus**: Interactive controls use semantic elements (`<button>` / proper ARIA roles), visible `:focus-visible` rings, and working `Esc` / `Cmd+Enter` / arrow navigation without focus traps leaking.
- **Responsive Clamping & Motion**: No clipped icons/buttons at `1024x680`, splitters stay clamped within viewport bounds, and animations respect `prefers-reduced-motion: reduce`.

## 4. Verification Reporting

Report verified static gates, exact `tauri-pilot` commands/windows/themes inspected, and any unverified native or window states clearly (e.g., if `pnpm tauri dev` was not running).
