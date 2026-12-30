# Rebased-rs Project Instructions

## Stack & Codegen
- Backend: Rust / Tauri v2 (`src-tauri/`); Frontend: Preact / TypeScript (`web/src/`).
- Never hand-edit `web/src/types/bindings.ts`. After changing Rust DTOs/commands/events, run `pnpm gen-types` (`bash scripts/gen-types.sh`).

## Verification Gates
- Docs/comments only: skip Rust commands unless a doctest changes.
- During Rust development, use `cargo check --locked -p <package>` for the affected package. Finish focused changes with `cargo test --locked -p <package>`, selecting the relevant test target or filter when appropriate. Do not run `check` just before a test that already compiles the same code.
- For high-risk or cross-layer code changes and the final code delivery, retain the CI gates: `cargo fmt --all -- --check`, `cargo test --locked --workspace`, and `cargo clippy --locked --workspace --all-targets`.
- After regenerating bindings for contract changes, verify drift with `pnpm gen-types --check` or a passing workspace test with `REBASED_TYPES_WRITE` unset; do not run both for the same revision.
- Frontend style: run `pnpm --dir web format` to apply Biome, and `pnpm --dir web format:check` and `pnpm --dir web lint` to verify. The gate covers hand-written TS, TSX and CSS (including tests and Vite config), not generated bindings/WASM, vendored assets or data fixtures. Keep type checking separate.
- Keep the frontend checks: `pnpm typecheck`, `node scripts/l10n-check.mjs`, and `pnpm --dir web test`. For runner changes, also run `python3 scripts/test_ui_fixture.py` and `python3 scripts/test_ui_runner.py`.
- If `src-tauri/tauri.conf.json`, `src-tauri/capabilities/*`, or `src-tauri/src/windows.rs` changed, also run `cargo check --workspace --all-targets`.
- Any edit under `web/src/**`, `src-tauri/tauri.conf.json`, or `src-tauri/src/windows.rs` must pass `.agents/skills/ui-verify/SKILL.md`.
- Do not default to release builds. Do not run Cargo commands concurrently against the same target directory.

## Security & Lifecycle Redlines
- Zero `innerHTML`, `outerHTML`, `dangerouslySetInnerHTML`, `document.write`, `eval`, or `new Function` in `web/src/**`.
- Validate filesystem and Git paths against symlink traversal and case-insensitive `.git` segment bypasses.
- Clean up DOM event listeners, `Blob` object URLs, and timers on unmount or window close.

## UI & CSS Discipline
- Always use module-prefixed CSS class names (e.g. `.log-right`, `.diff-header`); never add bare global names like `.right`, `.left`, `.header`, or `.title`.
- Support both light and dark themes, verify `data-tauri-drag-region` does not swallow button clicks, and exercise trigger buttons to confirm dialogs/tabs open and close cleanly.

## Git & Workflow Hygiene
- Validate changes locally before committing using the relevant gates above.
- Keep commits focused. Leave unrelated work untouched and push only on explicit request.
- Verify a clean merge before deleting a worktree.

## Release verification
- Use the repository tauri-package skill for macOS builds. Check Python 3.11+ and jq first. Run `pnpm bump patch` for a patch release, update CHANGELOG.md, then run `python3 scripts/check-version.py "v$(jq -er .version package.json)"`.
- For release gate edits run `bash scripts/test-release-checks.sh` offline. Keep the same-repository, main, exact SHA and event filters. Push the prepared version to main and let Checks call Release. Do not wait locally or create a tag by hand. Manual tag pushes retain the exact-commit Checks gate.
- Verify the newly built DMG with `bash scripts/verify-dmg.sh "$(jq -er .version package.json)"`. Distinguish the local build from the CI artifact. CI tags the checked commit and publishes a new version automatically after verifying both uploaded digests. Treat a version bump pushed to main as a public release.
