---
name: ui-audit
description: Read-only Rebased-rs UI and UX audit organized around real user journeys. Use for exploratory reviews, workflow gaps, and accessibility or layout findings, not to edit or auto-fix the app.
license: Apache-2.0
allowed-tools: Read, Grep, Glob, Bash
---

# Rebased-rs UI and UX Audit

## 1. Pick a bounded journey

Identify the user's goal and intended entry point. Pick one initial UI mount state that matters (for example, the Commit panel open with two repositories, or the Log focused on a non-current branch); add another only if it changes the conclusion.

Useful journeys include opening and switching repos, inspecting a new file's diff before staging, right-clicking a non-current branch to Update or Push, and resolving or closing a secondary window. At each step ask: What would the user expect? Which repository, branch, or file would actually receive the action? What feedback or recovery is visible?

## 2. Inspect without changing production state

Keep the checkout, normal app data, and real repositories read-only. Static traces or browser mock are suitable for bounded exploration; if exercising a UI action could mutate state, use only a verified isolated disposable fixture. Follow [ui-verify](../ui-verify/SKILL.md) for evidence limits and native isolation. Do not assume an existing running instance is isolated.

Assess discoverability, keyboard/focus, layout clarity, and feedback after success, failure, or cancellation where relevant. Use a long label, empty data, dark theme, or narrow window only when it helps answer a specific question. Prefer a reproducible entry-to-result trace over a mandatory theme/viewport matrix.

## 3. Hand off findings

Rank findings by user impact: wrong target, risk to edits, blocked completion, then friction or polish. For each, record the initial mount state, short action sequence, expected and observed result, evidence type (native, mock, or static inference), and the exact relevant code location. Do not pass off an unrun scenario as a fixed or confirmed defect.

When helpful, leave a reusable regression case: starting fixture, entry point, one positive assertion, and one invariant (for example, the other repo's status and refs remain unchanged). Hand fixes off to the appropriate workflow; this audit does not alter code, tests, or settings.
