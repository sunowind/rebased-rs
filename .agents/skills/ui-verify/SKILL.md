---
name: ui-verify
description: Choose and run the Rebased-rs verification gates for UI changes, and distinguish static, browser-mock, and isolated native macOS evidence. Use after editing web/src, Tauri capabilities/config, or native windows, or when asked to verify UI behavior.
license: Apache-2.0
allowed-tools: Read, Grep, Glob, Bash
---

# Rebased-rs UI Verification

This skill owns the verification scope and handoff. Follow [AGENTS.md](../../../AGENTS.md) for repository-wide gates and redlines; this skill does not replace them. For native WebView checks, use the repository-owned [tauri-pilot](../tauri-pilot/SKILL.md) after verifying isolation below. Do not substitute an upstream-installed skill.

## 1. Set the acceptance check

Write the affected entry point, starting state, action, expected visible result, and expected underlying state if Git or disk is involved. Name one relevant negative path, such as cancel, an empty selection, a dirty file, or a second repository. Use the entry the user actually uses; a toolbar and a context menu are distinct when they route differently.

## 2. Select and run the gates

Run the applicable gates from AGENTS.md after the last change. Targeted regressions supplement those gates; they do not replace them. Choose runtime checks by impact, not by screenshot count.

- **UI baseline:** run `pnpm --dir web typecheck`, `pnpm --dir web build`, and `node scripts/l10n-check.mjs`. Keep new user-facing strings in literal `t('...')` and do not edit generated bindings by hand.
- **Frontend behavior:** use the closest component or store regression. Exercise the touched control and check the requested behavior, not just that it mounted.
- **Git / IPC / lifecycle:** run a focused Rust or contract regression and verify the UI path against real state when it crosses into Git, disk, native menus, or window lifecycle. Check the result independently (for example, Git status, refs, index, or file content). Follow the additional Rust and binding checks in AGENTS.md when applicable.
- **Visual changes:** inspect only the affected view and states; check keyboard/focus and overflow, themes, or narrow widths as affected. For native titlebar/drag, window close, or multi-window behavior, use an isolated native run rather than treating a browser render as proof.

## 3. Verify on the right surface

- **Static or component tests** prove only the code path or assertions exercised. **Browser mock** can prove rendering, selection, layout, and browser controls; it does not verify Rust IPC effects, Git mutations, or macOS window behavior.
- **Native macOS** requires a debug build and verified isolation. Record the test process PID and unique bundle ID; verify its app-data directory is separate from the normal app. Before `ping` or `windows`, confirm the explicit Unix socket belongs to that PID, for example with `lsof -a -p "$pid" -U`. Then check the intended window and independently compare the displayed repository’s full path to the disposable fixture path, not just its name. Use only disposable repositories and a temporary local bare remote if needed. If anything mismatches or cannot be verified, stop without interacting; a socket ping or isolation flag alone is not proof.
- Consult [tests/ui/README.md](../../../tests/ui/README.md) and the current runner before promising automation. The repository's scenario runner requires a prepared isolated app, the Pilot CLI, and explicit socket selection; it does not make a normal running app safe. If a separate launcher exists, verify its prerequisites and isolation rather than assuming it works. A passing fixture/runner self-test is not a native scenario run.
- On the isolated instance, reproduce the acceptance path, check outcomes and console errors, and capture a screenshot only when it contributes useful evidence. Clean up only resources created for the run. If tooling, GUI access, or isolation is missing, report the native path as **not verified**, with the reason; do not imply mock or CI substituted for it.

## 4. Report

State the covered entry points, commands and pass/fail results, what the runtime actually verified, and any relevant check not run. Distinguish a check that is not applicable from one blocked by tooling or isolation.
