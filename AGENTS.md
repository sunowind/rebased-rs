# Rebased-rs Project Instructions

## Stack & Codegen
- Backend: Rust / Tauri v2 (`src-tauri/`); Frontend: Preact / TypeScript (`web/src/`).
- Never hand-edit `web/src/types/bindings.ts`. After changing Rust DTOs/commands/events, run `pnpm gen-types` (`bash scripts/gen-types.sh`).

## Verification Gates
- Standard checks: `pnpm typecheck`, `node scripts/l10n-check.mjs`, `pnpm test` (`cargo test --workspace && pnpm --dir web test`).
- If `src-tauri/tauri.conf.json`, `src-tauri/capabilities/*`, or `src-tauri/src/windows.rs` changed, also run `cargo check --workspace --all-targets`.
- Any edit under `web/src/**`, `src-tauri/tauri.conf.json`, or `src-tauri/src/windows.rs` must pass `.agents/skills/ui-verify/SKILL.md`.

## Security & Lifecycle Redlines
- Zero `innerHTML`, `outerHTML`, `dangerouslySetInnerHTML`, `document.write`, `eval`, or `new Function` in `web/src/**`.
- Validate filesystem and Git paths against symlink traversal and case-insensitive `.git` segment bypasses.
- Clean up DOM event listeners, `Blob` object URLs, and timers on unmount or window close.

## UI & CSS Discipline
- Always use module-prefixed CSS class names (e.g. `.log-right`, `.diff-header`); never add bare global names like `.right`, `.left`, `.header`, or `.title`.
- Support both light and dark themes, verify `data-tauri-drag-region` does not swallow button clicks, and exercise trigger buttons to confirm dialogs/tabs open and close cleanly.

## Git & Workflow Hygiene
- Validate changes locally before committing. Run the relevant checks above, plus `pnpm gen-types --check` for contract changes and both Python UI harness tests for runner changes.
- Keep commits focused. Leave unrelated work untouched and push only on explicit request.
- Verify a clean merge before deleting a worktree.
