# tests/ui — macOS desktop UI regression scenarios

Declarative [tauri-pilot](https://crates.io/crates/tauri-pilot-cli) scenarios that drive the real
WKWebView of the Rebased-rs workbench: a real gesture in the DOM, the real typed `commands.*`
round trip to the Rust host, and a real assertion on the rendered result. They complement the unit tests
(`cargo test --workspace`, `pnpm --dir web test`); they are not a replacement for them.

```
tests/ui/01-log-and-diff.toml              log table, commit details, embedded diff, Next/Previous File, side-by-side
tests/ui/02-new-tag-dialog.toml            commit context menu → `ops.tag` dialog → tag pill in the log
tests/ui/03-commit-and-stash.toml          Commit tool window: add the untracked file, commit the working tree, pop the fixture stash
tests/ui/04-standalone-diff-window.toml    "Open in New Window" diff window + Blame view of the main window
tests/ui/05-merge-conflict-handshake.toml  merge feature/conflict → Conflicts dialog → 3-way merge window request → close
tests/ui/06-log-new-branch.toml           New Branch from the Log sidebar → cancel; branch and refs stay unchanged
```

## Prerequisites

1. **`tauri-pilot` 0.8.2**, matching the plugin in [Cargo.lock](../../Cargo.lock).
   From an already reviewed installation, check `tauri-pilot --version` before use and pass its
   absolute path via `TAURI_PILOT`. If installing intentionally, use
   `cargo install tauri-pilot-cli --version '=0.8.2' --locked` with an isolated `--root`.
   The [Rebased Pilot Skill](../../.agents/skills/tauri-pilot/SKILL.md) is checked into this
   repository; skip upstream agent-skill installation. When updating Pilot, review the
   CLI and plugin changes together and verify isolated scenarios before updating this pin.
2. **A separate debug instance and its dedicated pilot socket.** Do not point the runner at an
   instance in use: scenarios reset the fixture and manipulate open windows. The pilot plugin is registered behind
   `#[cfg(debug_assertions)]` (`src-tauri/src/lib.rs`), so a release build exposes no socket.

   Configure and verify isolation before running. Set `TAURI_PILOT_SOCKET` to the isolated
   instance's socket and `UI_TEST_ISOLATED=1`. The runner refuses socket auto-discovery.
   Before running, verify the socket belongs to the expected PID and the app data directory is
   separate, as described in [UI verification](../../.agents/skills/ui-verify/SKILL.md).
   Start with no existing `diff-` or `merge-` windows: reused window labels cannot prove that
   the current scenario opened a new window and are reported as failures.
3. **English UI** — Settings → Appearance → Language → English. The scenarios assert the English
   IntelliJ texts, which the components expose as `aria-label` / `data-tip` (for example
   `[aria-label="Next File"]` and `.ref-label[data-tip="v0.1.0-test"]`). The Chinese bundle would
   change those strings, and label-based selectors would stop matching.
4. Node.js is on `PATH` (the runner uses it to parse `tauri-pilot windows --json`).

## Running

```bash
UI_TEST_ISOLATED=1 TAURI_PILOT_SOCKET=/path/to/isolated.sock pnpm test:ui
UI_TEST_ISOLATED=1 TAURI_PILOT_SOCKET=/path/to/isolated.sock bash scripts/run-ui-tests.sh 03
```

The runner

1. resolves `tauri-pilot` and refuses to start when `tauri-pilot ping` does not answer (exit code 2),
2. recreates the fixture repository **before every scenario** (exit code 2 when that fails), so each
   scenario starts from the exact same Git state even after a previous scenario committed, tagged or
   merged,
3. runs every scenario with `--screenshots-dir /tmp/rebased-ui-failures`,
4. checks the secondary windows opened by scenarios 04/05 (`diff-…`, `merge-…`) with
   `tauri-pilot --window <label>`,
5. prints a PASS/FAIL summary; exit code 0 = green, 1 = at least one scenario (or secondary-window
   check) failed.

A failed step prints the failing assertion and writes a PNG of the window to the screenshots
directory.

## The fixture repository

`scripts/create-ui-fixture-repo.sh` generates `/tmp/rebased-ui-fixture`
(`FIXTURE_DIR` overrides it; the scenarios hard-code the default path, so keep it unless you also
edit the `root` constant in their first step):

| Ref / state | Content |
| --- | --- |
| `main` @ c1 | `fixture: initial commit` — `README.md`, `src/app.txt` (40 lines), `src/util.txt`, `src/conflict.txt`, `notes/` |
| `main` @ c2 | `fixture: two changed files` — `src/app.txt` + `src/util.txt` (one commit, two files → Diff Next/Previous File) |
| `feature/conflict` @ c3 | `fixture: feature side of the conflict` — `src/conflict.txt` line 3 |
| `main` @ c4 | `fixture: main side of the conflict` — the same line 3, so merging `feature/conflict` conflicts |
| `stash@{0}` | `fixture: stash of the util change` — a `src/util.txt` change kept **out** of the working tree |
| working tree | `src/app.txt` modified, `notes/scratch.txt` untracked |

The repository is hermetic: frozen author/committer identity and dates, no hooks, no signing, no
remote, no global/system Git config. Only the contents of the `rebased-ui-fixture*` directory under
`/tmp` are deleted, never the directory itself and nothing outside `/tmp`.

The stash exists because the **Stash** tab is only reachable when a stash is present
(`commitSidebar.tsx` hides the tab while `stashes.length === 0`). Its change touches `src/util.txt`,
which scenario 03 does not commit, so `Pop` applies cleanly *after* the commit scenario.

## Conventions used by the scenarios

- **Real gestures, real host calls.** Rows are selected and context menus are opened with real
  `mousedown` / `contextmenu` events, dialogs are filled through the same inputs a user types into,
  and every action goes through the app's own typed commands (`commands.logAction`,
  `commands.commitCommit`, `commands.branchesRunRef`, …). No IPC shortcut is used to fake a state.
- **`eval` only where CSS cannot express the check**: text search in a virtualized row, picking a
  menu entry by its label (menus are plain divs without `data-testid`), computed style of the
  side-by-side code column, and short polling loops (≤ 7 s, under the bridge's 10 s eval timeout)
  for re-renders that follow a host round trip.
- **Selectors come from the components**, not from guesses: `.log-table` / `.log-row` /
  `.subject-text` (`log/table.tsx`), `.diff-body.side` / `.diff-row` / `.code.right`
  (`diff/DiffViewer.tsx`), `.commit-panel` / `.commit-buttons .ui-btn.primary` (`commit/commitPanel.tsx`),
  `.dialog-root[aria-label="…"]` (`dialog/frame.tsx`), `.conflicts-table`
  (`dialog/dialogs/commit/conflictsDialog.tsx`), `.mg-pane` (`merge/main.tsx`).
- Every scenario opens with the same **setup step**: it closes every open repository, reopens
  `/tmp/rebased-ui-fixture`, activates it, dismisses stale balloons and installs an error collector
  (`window.__pilotErrors`) that the last step asserts to be empty. The setup calls the typed
  `app_get_state` / `app_close_repo` / `app_open_repo` / `app_set_active_repo` commands directly.
  Closing the repository first
  guarantees fresh tabs and log rows instead of cached state from the previous run.
  Scenario 03 also demonstrates the one non-obvious default: only tracked changes are checked for a
  commit (`auto_include` in `crates/rebased-core/src/commit/changelists.rs`), so the untracked
  fixture file is added to VCS through its context menu before the commit.
- The scenarios assume **default UI settings** except where they explicitly toggle one: the log diff
  preview is off by default (`show_diff_preview: false` in `crates/rebased-core/src/log/service.rs`)
  and scenario 01/04 turn it on through View Options ▸ Configure Layout ▸ Show Diff Preview, and the
  branches pane starts collapsed and scenario 05 opens it through the left stripe.

## Secondary windows

`diff-…` and `merge-…` are separate webviews, and a scenario step can only act on the window the
`run` command is attached to. The runner therefore checks them from the outside:

```bash
# Set TAURI_PILOT_SOCKET to the verified isolated socket first.
tauri-pilot --socket "${TAURI_PILOT_SOCKET:?set the verified isolated socket}" windows
# Set DIFF_WINDOW and MERGE_WINDOW to the labels returned by windows.
tauri-pilot --socket "${TAURI_PILOT_SOCKET:?}" --window "${DIFF_WINDOW:?}" assert visible ".diff-body.side"
tauri-pilot --socket "${TAURI_PILOT_SOCKET:?}" --window "${MERGE_WINDOW:?}" assert count ".mg-pane" 3
```

Close any secondary windows left open or restart the isolated app before the next run.
The fixture reset deletes their files, so stale windows can show already-loaded content. See
[Focused native Merge draft lifecycle](#focused-native-merge-draft-lifecycle) for the difference
between the native close button and the in-editor Save and Close control.

## Maintenance notes

- **Keep `web/src/**` untouched.** When a class name or a label changes, update the scenario in the
  same change — the selector is the contract. Prefer a stable `aria-label` / `data-tip` over a
  positional selector, and prefer an `eval` text check over a CSS `:nth-child` guess.
- **Never `git add` the fixture.** It lives in `/tmp`, never in the repository.
- Check the shell script and run the harness self-tests without Rebased. These do not run the
  desktop scenarios. Do not use `tauri-pilot run` as a static check: without an explicit socket it
  can connect to an already-running debug app.

  ```bash
  bash -n scripts/run-ui-tests.sh
  python3 scripts/test_ui_fixture.py && python3 scripts/test_ui_runner.py
  ```

- Screenshots of failed steps land in `/tmp/rebased-ui-failures` (`UI_TEST_SCREENSHOTS` overrides it).

### Focused native Merge draft lifecycle

Start a **fresh English, isolated debug app** with no repositories. Use a Pilot wrapper
that verifies the explicit socket belongs to the isolated PID and confirms its separate
app data before each command. Pass an existing scratch directory under `/tmp`:

```bash
bash tests/ui/merge-save-reopen.sh /absolute/path/to/verified-pilot-wrapper /tmp/your-scratch
# On another fresh isolated profile, skip the gutter action and type only:
bash tests/ui/merge-save-reopen.sh /absolute/path/to/verified-pilot-wrapper /tmp/your-scratch typed-only
```

This is separate from the numbered fixture-reset runner. It creates a disposable Git
conflict, opens the conflict from the Commit tool's operation banner, and uses the actual
Merge WebView's editor and buttons. It checks that Continue Merge keeps the draft open
and that Save and Close saves the exact bytes without changing HEAD, MERGE_HEAD,
the index (including all conflict stages), or an unrelated file. It then reopens the
same file from the **same** Conflicts dialog and checks the displayed draft independently.
It also closes the entire Conflicts dialog and checks the exact persisted draft in a fresh
ordinary Git merge session, with the index still unresolved. It does not verify native
title-bar clicks or a full app restart. The fixture and oracle remain under the supplied scratch directory.

Native Merge window close saves the draft directly; the in-window Save and Close
button confirms a dirty Result first. Both freeze Result editing while the
checkpoint or final save is pending, and a failed save restores editing.
