//! `merge:<winId>` scope: the standalone three-pane merge window
//! (docs/CONTRACTS.md §6).
//!
//! Methods: `getInit` (the `MergeInit` payload, continuing the saved
//! progress), `progress` (debounced checkpoint), `flushAndClose` (persist the
//! result and destroy the window — handshake step 3+4), `saveSettings` and
//! `compare` (standalone diff window between the stages).

use rebased_types::MergeResult;
use rebased_types::{MergeFinish, MergeSettings};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, State};

use rebased_core::exec::ExecOptions;

use crate::dialog_host::emit_typed_to;
use crate::errors::{invalid, parse_value, str_field, to_json, unknown_method};
use crate::handlers::dialog::DialogRowsEvent;
use crate::rpc::RpcError;
use crate::windows::{self, DiffWindowRequest, MergeWindowEntry, MAIN_WINDOW};
use crate::AppState;

/// Dispatches `merge:<winId>`.
pub async fn dispatch(
    app: &AppHandle,
    state: &AppState,
    win_id: &str,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    let entry = windows::merge_entry(state, win_id)?;
    let params = params.unwrap_or(Value::Null);
    match method {
        "getInit" => {
            let init = state
                .conflicts
                .open_file_merge(&entry.session_id, &entry.file_path)
                .await?;
            to_json(&init)
        }
        // Debounced checkpoints of the webview (`progress`) persist the
        // current result as "Save and Close" progress.
        "progress" => {
            let finish: MergeFinish = parse_value(params, "merge.progress")?;
            if finish.result != MergeResult::Cancel || finish.content_modified {
                let followup =
                    after_merge_event(state, &entry, finish, MergeEvent::Progress).await?;
                emit_rows(app, &followup);
            }
            Ok(Value::Null)
        }
        // Handshake step 3+4: persist, then destroy the window.
        "flushAndClose" => {
            let finish: MergeFinish = parse_value(params, "merge.flushAndClose")?;
            let followup = after_merge_event(state, &entry, finish, MergeEvent::Finish).await?;
            emit_rows(app, &followup);
            if followup.session_ended {
                // The staged file changed the Commit tool window.
                let _ = crate::handlers::commit::broadcast_state(app, state).await;
            }
            windows::destroy_merge_window(app, state, win_id);
            Ok(Value::Null)
        }
        "saveSettings" => {
            let settings: MergeSettings = parse_value(params, "merge.saveSettings")?;
            state.conflicts.save_merge_settings(&settings)?;
            state.conflicts.set_editor_ignore(
                &entry.session_id,
                &entry.file_path,
                settings.ignore,
            )?;
            Ok(Value::Null)
        }
        "compare" => {
            let mode = str_field(&params, "mode")
                .ok_or_else(|| invalid("merge.compare requires a mode"))?;
            let reversed = is_reversed(state, &entry).await;
            let (before, after) = compare_revisions(&mode, reversed)?;
            windows::open_diff_window(
                app,
                &DiffWindowRequest::diff(&entry.root, &entry.file_path, &before, &after),
            )?;
            Ok(Value::Null)
        }
        other => Err(unknown_method(&format!("merge:{win_id}"), other)),
    }
}

// ---------------------------------------------------------------- follow-up

/// Which merge-window call produced an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeEvent {
    /// `progress`: a debounced checkpoint, the window stays open.
    Progress,
    /// `flushAndClose`: the window is about to be destroyed.
    Finish,
}

/// What the host still has to do after a merge event (Tauri-free so the
/// follow-up can be unit-tested).
#[derive(Debug, Clone, PartialEq)]
pub struct MergeFollowup {
    /// `(dialogId, rows payload)` of a `commit.conflicts` dialog that must
    /// receive a fresh `rows` event.
    pub rows: Option<(String, Value)>,
    /// A standalone `commit.mergeConflict` session was staged and ended.
    pub session_ended: bool,
}

/// Applies one checkpoint / finish of a merge window and runs the follow-up
/// of the owning Conflicts dialog or single-file session:
///
/// - the progress is persisted through `ConflictsService::save_file_progress`;
/// - a standalone `commit.mergeConflict` window stages its file (unless the
///   result was `CANCEL`) and ends its session, so nothing leaks;
/// - a window opened from the Conflicts dialog produces the refreshed `rows`
///   payload for `dialog:<dialogId>` (resolved state / `Accept and Finish`).
pub async fn after_merge_event(
    state: &AppState,
    entry: &MergeWindowEntry,
    finish: MergeFinish,
    event: MergeEvent,
) -> Result<MergeFollowup, RpcError> {
    let cancelled = finish.result == MergeResult::Cancel;
    state
        .conflicts
        .save_file_progress(&entry.session_id, &entry.file_path, finish)
        .await?;

    let mut session_ended = false;
    if entry.standalone_single_file && event == MergeEvent::Finish {
        if !cancelled {
            stage_conflicted_file(state, &entry.root, &entry.file_path).await?;
            if let Some(repo) = state.repos.get(&entry.root) {
                let _ = repo.refresh().await;
            }
        }
        state.conflicts.end_session(&entry.session_id);
        session_ended = true;
    }

    let rows = match &entry.conflicts_dialog_id {
        Some(dialog_id) => {
            let snapshot = state.conflicts.session_snapshot(&entry.session_id).await?;
            Some((
                dialog_id.clone(),
                crate::handlers::dialog::snapshot_payload(state, &snapshot),
            ))
        }
        None => None,
    };
    Ok(MergeFollowup {
        rows,
        session_ended,
    })
}

/// `git add -- <path>` of one merged file (the checked path is repository
/// relative and validated).
pub async fn stage_conflicted_file(
    state: &AppState,
    root: &str,
    rel_path: &str,
) -> Result<(), RpcError> {
    crate::handlers::validate_repo_relative_path(root, rel_path)?;
    let out = state
        .executor
        .run_with(
            Some(std::path::Path::new(root)),
            &["add", "--", rel_path],
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    if out.exit_code != 0 {
        return Err(invalid(format!(
            "git add -- {rel_path} failed: {}",
            out.stderr
        )));
    }
    Ok(())
}

/// Typed Stage-2 counterpart of the `merge:<winId>` / `merge:closeRequested`
/// handshake event (docs/CONTRACTS.md §6).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct MergeCloseRequestedEvent {
    pub session_id: String,
}

/// Emits the typed merge-window close-requested handshake.
pub fn emit_close_requested(app: &AppHandle, label: &str, _scope: &str, session_id: String) {
    emit_typed_to(app, label, &MergeCloseRequestedEvent { session_id });
}

/// Emits the refreshed `rows` payload to the owning Conflicts dialog.
fn emit_rows(app: &AppHandle, followup: &MergeFollowup) {
    if let Some((dialog_id, payload)) = &followup.rows {
        emit_typed_to(
            app,
            MAIN_WINDOW,
            &DialogRowsEvent {
                dialog_id: dialog_id.clone(),
                rows: payload.clone(),
            },
        );
    }
}

/// Whether "yours" is git's stage 3 (a rebase / a reversed restore).
///
/// The owning Conflicts session is authoritative: it carries the reversal of
/// a Stash / Shelf restore (`SessionContext::reverse`), where no rebase is in
/// progress at all. Only when the session is gone (already ended) fall back
/// to the repository's ongoing operation.
async fn is_reversed(state: &AppState, entry: &MergeWindowEntry) -> bool {
    if let Some(reversed) = state.conflicts.is_session_reversed(&entry.session_id).await {
        return reversed;
    }
    state
        .repos
        .get(&entry.root)
        .map(|repo| repo.detect_operation() == rebased_types::OngoingOperation::Rebase)
        .unwrap_or(false)
}

/// Stage revisions of a `compare` mode: `:1` = base, stage 2 = ours
/// (left/yours), stage 3 = theirs (right), `WORKTREE` = the result.
pub fn compare_revisions(mode: &str, reversed: bool) -> Result<(String, String), RpcError> {
    let (ours, theirs) = if reversed { (":3", ":2") } else { (":2", ":3") };
    let pair = match mode {
        "left-right" => (ours, theirs),
        "base-left" => (":1", ours),
        "base-right" => (":1", theirs),
        "base-result" => (":1", "WORKTREE"),
        "left-result" => (ours, "WORKTREE"),
        "result-right" => ("WORKTREE", theirs),
        other => return Err(invalid(format!("unknown compare mode {other:?}"))),
    };
    Ok((pair.0.to_string(), pair.1.to_string()))
}

// ---------------------------------------------------------------- Stage 2 typed commands
//
// Every typed command routes through the existing [`dispatch`] (which keeps
// the `merge_entry` / `validate_repo_relative_path` handshake intact). The
// `winId` is an explicit argument; `MergeInit` / `MergeFinish` are reused
// `rebased-types` DTOs.

async fn call(
    app: &AppHandle,
    state: &AppState,
    win_id: &str,
    method: &str,
    params: &impl Serialize,
) -> Result<Value, RpcError> {
    let value = serde_json::to_value(params)
        .map_err(|e| RpcError::new("unknown", format!("params serialization failed: {e}")))?;
    dispatch(app, state, win_id, method, Some(value)).await
}

fn parse_result<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, RpcError> {
    serde_json::from_value(value)
        .map_err(|e| RpcError::new("unknown", format!("result serialization failed: {e}")))
}

/// `Partial`-free mirror of `rebased_types::MergeSettings` — the legacy
/// `merge.saveSettings` parses its params as the settings object itself.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct MergeSaveSettingsParams {
    pub highlight: rebased_types::HighlightMode,
    pub ignore: rebased_types::IgnorePolicy,
    pub sync_scroll: bool,
    pub auto_apply: bool,
    pub collapse_unchanged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct MergeCompareParams {
    pub mode: rebased_types::CompareMode,
}

#[tauri::command]
#[specta::specta]
pub async fn merge_get_init(
    app: AppHandle,
    state: State<'_, AppState>,
    win_id: String,
) -> Result<rebased_types::MergeInit, RpcError> {
    parse_result(call(&app, state.inner(), &win_id, "getInit", &()).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn merge_progress(
    app: AppHandle,
    state: State<'_, AppState>,
    win_id: String,
    finish: MergeFinish,
) -> Result<(), RpcError> {
    call(&app, state.inner(), &win_id, "progress", &finish)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn merge_flush_and_close(
    app: AppHandle,
    state: State<'_, AppState>,
    win_id: String,
    finish: MergeFinish,
) -> Result<(), RpcError> {
    call(&app, state.inner(), &win_id, "flushAndClose", &finish)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn merge_save_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    win_id: String,
    params: MergeSaveSettingsParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), &win_id, "saveSettings", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn merge_compare(
    app: AppHandle,
    state: State<'_, AppState>,
    win_id: String,
    params: MergeCompareParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), &win_id, "compare", &params)
        .await
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support;
    use crate::test_state;
    use serde_json::json;

    fn finish(result: &str) -> MergeFinish {
        serde_json::from_value(json!({
            "result": result,
            "lines": [],
            "states": [],
            "contentModified": false,
        }))
        .unwrap()
    }

    fn entry(
        session_id: &str,
        root: &str,
        path: &str,
        dialog: Option<&str>,
        standalone: bool,
    ) -> MergeWindowEntry {
        MergeWindowEntry {
            session_id: session_id.to_string(),
            root: root.to_string(),
            file_path: path.to_string(),
            conflicts_dialog_id: dialog.map(str::to_string),
            standalone_single_file: standalone,
            state: windows::MergeWindowState::new(),
        }
    }

    #[test]
    fn compare_modes_map_onto_the_conflict_stages() {
        assert_eq!(
            compare_revisions("left-right", false).unwrap(),
            (":2".into(), ":3".into())
        );
        // During a rebase "yours" is stage 3.
        assert_eq!(
            compare_revisions("left-right", true).unwrap(),
            (":3".into(), ":2".into())
        );
        assert_eq!(
            compare_revisions("base-result", false).unwrap(),
            (":1".into(), "WORKTREE".into())
        );
        assert_eq!(
            compare_revisions("left-result", false).unwrap(),
            (":2".into(), "WORKTREE".into())
        );
        assert_eq!(
            compare_revisions("result-right", false).unwrap(),
            ("WORKTREE".into(), ":3".into())
        );
        assert!(compare_revisions("nope", false).is_err());
    }

    /// A Stash / Shelf restore reverses "yours" and "theirs" while no
    /// ongoing operation is reported by the repository, so `merge.compare`
    /// must take the direction from the owning Conflicts session.
    #[tokio::test]
    async fn stash_restore_compare_follows_the_session_reversal() {
        let dir = test_support::init_repo("merge-stash-compare");
        test_support::write(&dir, "a.txt", "a\nSTASH\nc\n");
        test_support::git(&dir, &["stash", "push", "-m", "wip"]);
        test_support::write(&dir, "a.txt", "a\nCOMMITTED\nc\n");
        test_support::commit_all(&dir, "committed");
        let out = test_support::git_may_fail(&dir, &["stash", "pop"]);
        assert!(
            out.contains("CONFLICT"),
            "stash pop did not conflict:\n{out}"
        );

        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let repo = state.repos.get(&root).unwrap();
        // No rebase / merge in progress: the repository alone would say the
        // sides are not reversed.
        assert_eq!(
            repo.detect_operation(),
            rebased_types::OngoingOperation::None
        );
        let context = rebased_core::conflicts::SessionContext {
            description: "Uncommitted changes from the stash".to_string(),
            left_title: vec![rebased_types::merge::TitlePart {
                text: "Uncommitted changes from the stash".to_string(),
                bold: None,
            }],
            right_title: vec![rebased_types::merge::TitlePart {
                text: "Uncommitted changes".to_string(),
                bold: None,
            }],
            reverse: true,
        };
        let session = state
            .conflicts
            .start_session(&repo, Some(context))
            .await
            .unwrap();
        let entry = entry(&session.session_id, &root, "a.txt", None, true);

        assert!(is_reversed(&state, &entry).await);
        // Yours (left) = stage 3 (the stashed change), theirs = stage 2.
        assert_eq!(
            compare_revisions("left-right", is_reversed(&state, &entry).await).unwrap(),
            (":3".into(), ":2".into())
        );

        // Once the session is gone the repository's operation decides again.
        state.conflicts.end_session(&session.session_id);
        assert!(!is_reversed(&state, &entry).await);
    }

    #[test]
    fn merge_finish_parses_the_frozen_shape() {
        let finish: MergeFinish = serde_json::from_value(json!({
            "result": "RESOLVED",
            "lines": ["a", "b"],
            "states": [],
            "contentModified": true,
        }))
        .unwrap();
        assert_eq!(finish.result, MergeResult::Resolved);
        assert_eq!(finish.lines.len(), 2);
        assert!(finish.content_modified);
    }

    /// A `MergeFinish` whose result lines and states mark every change as
    /// accepted on both sides (the merge window's "apply both" state).
    async fn resolved_finish(state: &crate::AppState, session_id: &str, path: &str) -> MergeFinish {
        let init = state
            .conflicts
            .open_file_merge(session_id, path)
            .await
            .unwrap();
        let progress = init.progress.expect("iterative merge progress");
        let states = progress
            .states
            .into_iter()
            .map(|mut state| {
                state.resolved_left = true;
                state.resolved_right = true;
                state
            })
            .collect();
        MergeFinish {
            result: MergeResult::Resolved,
            lines: progress.lines,
            states,
            content_modified: false,
        }
    }

    /// A merge window opened from the Conflicts dialog refreshes its `rows`
    /// payload after every checkpoint, so the resolved state and the
    /// `Accept and Finish` button follow the merge window.
    #[tokio::test]
    async fn dialog_windows_refresh_the_conflicts_rows() {
        use test_support::{git, write};

        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.add(test_support::init_conflicted_repo("merge-rows"));
        write(&dir, "other.txt", "unrelated\n");
        let heads = git(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]);
        let index = git(&dir, &["ls-files", "--stage"]);
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let repo = state.repos.get(&root).unwrap();
        let session = state.conflicts.start_session(&repo, None).await.unwrap();
        let entry = entry(&session.session_id, &root, "a.txt", Some("dlg-42"), false);

        // A checkpoint (progress) neither ends the session nor stages it.
        let progress = after_merge_event(
            &state,
            &entry,
            resolved_finish(&state, &session.session_id, "a.txt").await,
            MergeEvent::Progress,
        )
        .await
        .unwrap();
        assert!(!progress.session_ended);
        assert!(state
            .conflicts
            .session_snapshot(&session.session_id)
            .await
            .is_ok());

        let (dialog_id, payload) = progress.rows.expect("rows payload for the dialog");
        assert_eq!(dialog_id, "dlg-42");
        assert_eq!(payload["rows"][0]["path"], "a.txt");
        assert_eq!(payload["rows"][0]["resolved"], true);
        assert_eq!(payload["canFinish"], true);

        // The finish event keeps the same session for the dialog flow and
        // also produces the refreshed rows.
        let mut result = resolved_finish(&state, &session.session_id, "a.txt").await;
        result.lines = vec!["typed result".into(), String::new()];
        result.content_modified = true;
        let finished = after_merge_event(&state, &entry, result, MergeEvent::Finish)
            .await
            .unwrap();
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"typed result\n");
        assert_eq!(
            std::fs::read(dir.join("other.txt")).unwrap(),
            b"unrelated\n"
        );
        assert_eq!(git(&dir, &["ls-files", "--stage"]), index);
        assert_eq!(git(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), heads);
        assert!(!finished.session_ended);
        assert!(finished.rows.is_some());
        assert!(state
            .conflicts
            .session_snapshot(&session.session_id)
            .await
            .is_ok());
    }

    /// A `commit.mergeConflict` window stages its file, ends its own session
    /// and reports no dialog rows.
    #[tokio::test]
    async fn standalone_windows_stage_the_file_and_end_the_session() {
        check_standalone_finish(MergeResult::Left, "main side\n").await;
        check_standalone_finish(MergeResult::Right, "feature side\n").await;
    }

    #[tokio::test]
    async fn standalone_apply_stages_the_typed_result_instead_of_either_side() {
        check_standalone_finish(MergeResult::Resolved, "typed result\n").await;
    }

    async fn check_standalone_finish(result: MergeResult, expected: &str) {
        use test_support::{git, write};

        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.add(test_support::init_conflicted_repo("merge-single"));
        write(&dir, "other.txt", "staged\n");
        git(&dir, &["add", "other.txt"]);
        write(&dir, "other.txt", "unstaged\n");
        let heads = git(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]);
        let stages = git(&dir, &["ls-files", "--unmerged", "--", "a.txt"]);
        assert_eq!(stages.lines().count(), 3);
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let repo = state.repos.get(&root).unwrap();
        let session = state.conflicts.start_session(&repo, None).await.unwrap();
        let entry = entry(&session.session_id, &root, "a.txt", None, true);

        // Native registration preflights the file, then getInit loads the
        // verified baseline before the editor sends a writing finish.
        state
            .conflicts
            .validate_manual_merge_file(&session.session_id, "a.txt")
            .await
            .unwrap();
        let init = state
            .conflicts
            .open_file_merge(&session.session_id, "a.txt")
            .await
            .unwrap();
        let progress = init.progress.expect("validated merge window progress");
        let draft = MergeFinish {
            result: MergeResult::Cancel,
            lines: vec!["typed draft".into(), String::new()],
            states: progress.states.clone(),
            content_modified: true,
        };
        let checkpoint = after_merge_event(&state, &entry, draft, MergeEvent::Progress)
            .await
            .unwrap();
        assert!(!checkpoint.session_ended);
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"typed draft\n");
        assert_eq!(
            git(&dir, &["ls-files", "--unmerged", "--", "a.txt"]),
            stages
        );

        let lines = match result {
            MergeResult::Left => init.left.split('\n').map(str::to_owned).collect(),
            MergeResult::Right => init.right.split('\n').map(str::to_owned).collect(),
            MergeResult::Resolved => vec!["typed result".into(), String::new()],
            MergeResult::Cancel => unreachable!("cancellation does not stage the file"),
        };
        let finish = MergeFinish {
            result,
            lines,
            states: progress
                .states
                .into_iter()
                .map(|mut state| {
                    state.resolved_left = true;
                    state.resolved_right = true;
                    state
                })
                .collect(),
            content_modified: true,
        };
        let followup = after_merge_event(&state, &entry, finish, MergeEvent::Finish)
            .await
            .unwrap();
        assert!(followup.session_ended);
        assert!(followup.rows.is_none());
        // The session is gone and the file is staged (no unmerged path left).
        assert!(state
            .conflicts
            .session_snapshot(&session.session_id)
            .await
            .is_err());
        let unmerged = test_support::git(&dir, &["ls-files", "--unmerged", "--", "a.txt"]);
        assert!(unmerged.is_empty(), "{unmerged}");
        assert_eq!(
            test_support::git(&dir, &["show", ":0:a.txt"]),
            expected,
            "the stage-zero blob contains the {result:?} result"
        );
        assert_eq!(
            std::fs::read(dir.join("a.txt")).unwrap(),
            expected.as_bytes()
        );
        assert_eq!(git(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), heads);
        assert_eq!(git(&dir, &["show", ":0:other.txt"]), "staged\n");
        assert_eq!(std::fs::read(dir.join("other.txt")).unwrap(), b"unstaged\n");
    }

    /// Cancelling a standalone window ends the session without staging.
    #[tokio::test]
    async fn standalone_cancel_only_ends_the_session() {
        let dir = test_support::init_conflicted_repo("merge-cancel");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let repo = state.repos.get(&root).unwrap();
        let session = state.conflicts.start_session(&repo, None).await.unwrap();
        let entry = entry(&session.session_id, &root, "a.txt", None, true);
        let followup = after_merge_event(&state, &entry, finish("CANCEL"), MergeEvent::Finish)
            .await
            .unwrap();
        assert!(followup.session_ended);
        assert!(state
            .conflicts
            .session_snapshot(&session.session_id)
            .await
            .is_err());
        let status = test_support::git(&dir, &["status", "--porcelain"]);
        assert!(status.contains("UU a.txt"), "{status}");
    }

    /// Destroying a standalone window recycles its Conflicts session.
    #[tokio::test]
    async fn destroyed_standalone_window_drops_its_session() {
        let dir = test_support::init_conflicted_repo("merge-destroyed");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let repo = state.repos.get(&root).unwrap();
        let session = state.conflicts.start_session(&repo, None).await.unwrap();
        let win_id = windows::merge_window_id(&session.session_id, "a.txt");
        state.merge_windows.lock().unwrap().insert(
            &win_id,
            &session.session_id,
            &root,
            "a.txt",
            None,
            true,
        );
        let removed = windows::on_merge_window_destroyed(&state, &win_id).expect("entry");
        assert!(removed.standalone_single_file);
        assert!(state.merge_windows.lock().unwrap().is_empty());
        assert!(state
            .conflicts
            .session_snapshot(&session.session_id)
            .await
            .is_err());
    }
}

/// The typed Stage-2 params must serialize to exactly the shapes the legacy
/// `merge:<winId>` dispatch parses (`MergeSettings` / `CompareMode`).
#[cfg(test)]
mod typed_wire_tests {
    use super::*;

    #[test]
    fn save_settings_params_are_the_merge_settings_dto() {
        let value = serde_json::to_value(&MergeSaveSettingsParams {
            highlight: rebased_types::HighlightMode::Words,
            ignore: rebased_types::IgnorePolicy::Trim,
            sync_scroll: true,
            auto_apply: false,
            collapse_unchanged: true,
        })
        .unwrap();
        assert_eq!(value["syncScroll"], true);
        assert_eq!(value["autoApply"], false);
        assert_eq!(value["collapseUnchanged"], true);
        let settings: MergeSettings = serde_json::from_value(value).unwrap();
        assert_eq!(settings.highlight, rebased_types::HighlightMode::Words);
        assert!(settings.sync_scroll);
    }

    #[test]
    fn compare_params_serialize_to_the_frozen_mode_string() {
        let value = serde_json::to_value(&MergeCompareParams {
            mode: rebased_types::CompareMode::BaseResult,
        })
        .unwrap();
        assert_eq!(value["mode"], "base-result");
        assert_eq!(
            compare_revisions("base-result", false).unwrap(),
            (":1".into(), "WORKTREE".into())
        );
    }
}
