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

use crate::dialog_host::emit_typed_to;
use crate::errors::{invalid, parse_value, to_json, unknown_method};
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
            let (init, editor_version) = state
                .conflicts
                .open_editor(&entry.session_id, &entry.file_path)
                .await?;
            to_json(&MergeEditorInit {
                init,
                editor_version,
            })
        }
        // Debounced checkpoints of the webview (`progress`) persist the
        // current result as "Save and Close" progress.
        "progress" => {
            let snapshot = parse_value(params, "merge.progress")?;
            let followup = after_merge_event(state, &entry, snapshot, MergeEvent::Progress).await?;
            emit_rows(app, &followup);
            Ok(Value::Null)
        }
        // Handshake step 3+4: persist, then destroy the window.
        "flushAndClose" => {
            let finish = parse_value(params, "merge.flushAndClose")?;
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
            let params: MergeSaveSettingsParams = parse_value(params, "merge.saveSettings")?;
            to_json(&state.conflicts.save_editor_settings(
                &entry.session_id,
                &entry.file_path,
                params.editor_version,
                &params.settings,
            )?)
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
    snapshot: MergeEditorSnapshot,
    event: MergeEvent,
) -> Result<MergeFollowup, RpcError> {
    let cancelled = snapshot.finish.result == MergeResult::Cancel;
    let version = snapshot.editor_version;
    if !state
        .conflicts
        .save_editor_progress(
            &entry.session_id,
            &entry.file_path,
            snapshot.finish,
            version,
            event == MergeEvent::Progress,
        )
        .await?
    {
        return Ok(MergeFollowup {
            rows: None,
            session_ended: false,
        });
    }

    let mut session_ended = false;
    if entry.standalone_single_file && event == MergeEvent::Finish {
        if !cancelled {
            state
                .conflicts
                .stage_editor_result(&entry.session_id, &entry.file_path, version)
                .await?;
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

/// Each click owns a separate immutable comparison. The diff window may
/// outlive its editor and can ask again when toggling collapsed context.
#[derive(Default)]
pub(crate) struct Comparisons {
    live: std::sync::Mutex<
        std::collections::HashMap<String, std::sync::Arc<rebased_core::conflicts::MergeComparison>>,
    >,
}

impl Comparisons {
    pub(crate) fn forget(&self, label: &str) {
        self.live.lock().expect("merge comparisons").remove(label);
    }

    pub(crate) fn read(
        &self,
        label: &str,
        p: &super::diff::DiffGetDiffParams,
    ) -> Result<std::sync::Arc<rebased_core::conflicts::MergeComparison>, RpcError> {
        self.live
            .lock()
            .expect("merge comparisons")
            .get(label)
            .filter(|snapshot| {
                p.repo_root == snapshot.root
                    && p.path == snapshot.path
                    && p.before.as_deref() == Some(snapshot.before)
                    && p.after.as_deref() == Some(snapshot.after)
            })
            .cloned()
            .ok_or_else(|| invalid("This merge comparison is not available"))
    }
}

fn open_comparison(
    state: &AppState,
    source: &str,
    win_id: &str,
    params: MergeCompareParams,
    open: impl FnOnce(&DiffWindowRequest) -> Result<String, RpcError>,
) -> Result<(), RpcError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    if source != windows::merge_window_label(win_id) {
        return Err(invalid("Wrong merge window"));
    }
    let entry = windows::merge_entry(state, win_id)?;
    if entry.state.destroying {
        return Err(invalid("The merge editor is closing"));
    }
    super::checked_repo_path(state, &entry.root, &entry.file_path)?;
    let snapshot = state.conflicts.compare_editor(
        &entry.session_id,
        &entry.root,
        &entry.file_path,
        params.editor_version,
        params.mode,
        params.result,
    )?;
    let mut request = DiffWindowRequest::diff(
        &snapshot.root,
        &snapshot.path,
        snapshot.before,
        snapshot.after,
    );
    let window_id = format!("compare-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let label = windows::diff_window_label(&window_id);
    request.window_id = Some(window_id);
    state
        .merge_comparisons
        .live
        .lock()
        .expect("merge comparisons")
        .insert(label.clone(), std::sync::Arc::new(snapshot));
    // Install before building the webview so even its first request sees the
    // snapshot. Do not hold the mutex during window creation.
    match open(&request) {
        Ok(actual) if actual == label => Ok(()),
        failed => {
            state.merge_comparisons.forget(&label);
            Err(failed
                .err()
                .unwrap_or_else(|| invalid("Unexpected comparison window")))
        }
    }
}

// ---------------------------------------------------------------- Stage 2 typed commands
//
// Snapshot comparisons bind their Tauri source directly. Other commands use [`dispatch`] (which keeps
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

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct MergeEditorInit {
    pub editor_version: u32,
    #[serde(flatten)]
    pub init: rebased_types::MergeInit,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct MergeEditorSnapshot {
    pub editor_version: u32,
    #[serde(flatten)]
    pub finish: MergeFinish,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct MergeSaveSettingsParams {
    pub editor_version: u32,
    #[serde(flatten)]
    pub settings: MergeSettings,
}

#[derive(Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct MergeCompareParams {
    pub mode: rebased_types::CompareMode,
    pub editor_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub result: Option<String>,
}

#[tauri::command]
#[specta::specta]
pub async fn merge_get_init(
    app: AppHandle,
    state: State<'_, AppState>,
    win_id: String,
) -> Result<MergeEditorInit, RpcError> {
    parse_result(call(&app, state.inner(), &win_id, "getInit", &()).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn merge_progress(
    app: AppHandle,
    state: State<'_, AppState>,
    win_id: String,
    finish: MergeEditorSnapshot,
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
    finish: MergeEditorSnapshot,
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
) -> Result<u32, RpcError> {
    parse_result(call(&app, state.inner(), &win_id, "saveSettings", &params).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn merge_compare(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    win_id: String,
    params: MergeCompareParams,
) -> Result<(), RpcError> {
    open_comparison(state.inner(), window.label(), &win_id, params, |request| {
        windows::open_diff_window(&app, request)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support;
    use crate::test_state;
    use serde_json::json;

    // These older route tests prepare the core directly, without a getInit binding.
    fn initial(finish: MergeFinish) -> MergeEditorSnapshot {
        MergeEditorSnapshot {
            finish,
            editor_version: 0,
        }
    }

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
            epoch: 1,
            state: windows::MergeWindowState::new(),
        }
    }

    fn assert_panes(diff: rebased_types::FileDiffResult, left: &str, right: &str) {
        use rebased_types::log::DiffLineKind::{Added, Removed};
        assert_eq!(diff.hunks.len(), 1);
        let pane = |exclude| {
            diff.hunks[0]
                .lines
                .iter()
                .filter(|l| l.t != exclude)
                .map(|l| l.s.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(pane(Added) == left);
        assert!(pane(Removed) == right);
    }

    #[tokio::test]
    async fn merge_compare_reads_the_requested_panes_before_progress() {
        use super::super::diff::DiffGetDiffParams;
        use rebased_types::CompareMode::*;
        use test_support::{git, write};
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.add(test_support::init_conflicted_repo("merge-compare"));
        write(&dir, "other.txt", "unrelated\n");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let repo = state.repos.get(&root).unwrap();
        let id = state
            .conflicts
            .start_session(&repo, None)
            .await
            .unwrap()
            .session_id;
        let win_id = windows::merge_window_id(&id, "a.txt");
        state
            .merge_windows
            .lock()
            .unwrap()
            .insert(&win_id, &id, &root, "a.txt", None, true);
        let owner = windows::merge_window_label(&win_id);
        let (init, editor_version) = state.conflicts.open_editor(&id, "a.txt").await.unwrap();
        let original = std::fs::read(dir.join("a.txt")).unwrap();
        let heads = git(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]);
        let index = git(&dir, &["ls-files", "--stage"]);
        let result = "unsaved 🐈\n";
        let prepare = |mode, text: Option<&str>| MergeCompareParams {
            editor_version,
            mode,
            result: text.map(str::to_owned),
        };
        let live = &state.merge_comparisons;
        let capture = |params| {
            let mut target = None;
            open_comparison(&state, &owner, &win_id, params, |request| {
                let label = windows::diff_window_label(&request.stable_id());
                assert!(!request.query().contains("unsaved"));
                assert_eq!(request.path, "a.txt");
                assert_eq!(request.repo_root, root);
                let query = DiffGetDiffParams {
                    repo_root: request.repo_root.clone(),
                    path: request.path.clone(),
                    old_path: None,
                    before: request.before.clone(),
                    after: request.after.clone(),
                    context: Some(3),
                };
                assert!(live.read(&label, &query).is_ok());
                target = Some((label.clone(), query));
                Ok(label)
            })
            .unwrap();
            target.unwrap()
        };
        for (mode, before, after, left, right, buffer) in [
            (
                LeftResult,
                "MERGE:2",
                "MERGE:RESULT",
                init.left.as_str(),
                result,
                Some(result),
            ),
            (
                ResultRight,
                "MERGE:RESULT",
                "MERGE:3",
                result,
                init.right.as_str(),
                Some(result),
            ),
            (
                LeftRight,
                "MERGE:2",
                "MERGE:3",
                &init.left,
                &init.right,
                None,
            ),
            (BaseLeft, "MERGE:1", "MERGE:2", &init.base, &init.left, None),
            (
                BaseResult,
                "MERGE:1",
                "MERGE:RESULT",
                &init.base,
                result,
                Some(result),
            ),
            (
                BaseRight,
                "MERGE:1",
                "MERGE:3",
                &init.base,
                &init.right,
                None,
            ),
        ] {
            let (label, query) = capture(prepare(mode, buffer));
            assert_eq!(query.before.as_deref(), Some(before));
            assert_eq!(query.after.as_deref(), Some(after));
            assert_panes(live.read(&label, &query).unwrap().diff(3), left, right);
            assert!(live.read("main", &query).is_err());
            assert!(live
                .read(
                    &label,
                    &DiffGetDiffParams {
                        path: "other.txt".into(),
                        ..query.clone()
                    }
                )
                .is_err());
            assert!(live
                .read(
                    &label,
                    &DiffGetDiffParams {
                        repo_root: "/elsewhere".into(),
                        ..query.clone()
                    }
                )
                .is_err());
            assert!(live
                .read(
                    &label,
                    &DiffGetDiffParams {
                        after: query.before.clone(),
                        ..query.clone()
                    }
                )
                .is_err());
            live.forget(&label);
            assert!(live.read(&label, &query).is_err());
        }
        let params = prepare(BaseResult, Some(result));
        assert!(
            open_comparison(&state, "main", &win_id, params.clone(), |_| unreachable!()).is_err()
        );
        assert!(open_comparison(
            &state,
            &owner,
            &win_id,
            prepare(BaseResult, None),
            |_| unreachable!()
        )
        .is_err());
        assert!(
            open_comparison(&state, &owner, &win_id, params.clone(), |_| Err(invalid(
                "build failed"
            )))
            .is_err()
        );
        assert!(live.live.lock().unwrap().is_empty());

        let (first, query) = capture(params.clone());
        let (second, _) = capture(prepare(BaseResult, Some("unsaved later")));
        assert_ne!(first, second);
        state.conflicts.open_editor(&id, "a.txt").await.unwrap();
        assert!(open_comparison(&state, &owner, &win_id, params, |_| unreachable!()).is_err());
        state.conflicts.end_session(&id);
        assert_panes(
            live.read(&first, &query).unwrap().diff(1000),
            &init.base,
            result,
        );
        assert_panes(
            live.read(&second, &query).unwrap().diff(1000),
            &init.base,
            "unsaved later",
        );
        live.forget(&first);
        live.forget(&second);
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), original);
        assert_eq!(
            std::fs::read(dir.join("other.txt")).unwrap(),
            b"unrelated\n"
        );
        assert_eq!(git(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), heads);
        assert_eq!(git(&dir, &["ls-files", "--stage"]), index);
    }

    #[tokio::test]
    async fn transient_editor_never_overwrites_an_external_edit_or_a_replaced_conflict() {
        use test_support::{commit_all, git, git_may_fail, isolated, write};
        if !isolated("handlers::merge::tests::transient_editor_never_overwrites_an_external_edit_or_a_replaced_conflict") {
            return;
        }
        let mut cleanup = test_support::Cleanup::new();
        for rebase in [true, false] {
            let dir = cleanup.repo("transient-editor");
            if rebase {
                git(&dir, &["switch", "-c", "topic"]);
                write(&dir, "a.txt", "topic\n");
                commit_all(&dir, "topic");
                git(&dir, &["switch", "main"]);
            } else {
                write(&dir, "a.txt", "stashed\n");
                git(&dir, &["stash", "push", "-m", "wip"]);
            }
            write(&dir, "a.txt", "main\n");
            commit_all(&dir, "main");
            let conflict = if rebase {
                git(&dir, &["switch", "topic"]);
                git_may_fail(&dir, &["rebase", "main"])
            } else {
                git_may_fail(&dir, &["stash", "pop"])
            };
            assert!(conflict.contains("CONFLICT"), "{conflict}");
            let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
            let state = test_state();
            let repo = state.repos.open(&dir).await.unwrap().unwrap();
            let context = (!rebase).then(|| rebased_core::conflicts::SessionContext {
                description: "Stash restore".into(),
                left_title: vec![],
                right_title: vec![],
                reverse: true,
            });
            let svc = &state.conflicts;
            let id = svc.start_session(&repo, context).await.unwrap().session_id;
            let win = entry(&id, &root, "a.txt", Some("conflict"), false);
            let (init, version) = svc.open_editor(&id, "a.txt").await.unwrap();
            let save = |text: &str, event| {
                let snapshot = MergeEditorSnapshot {
                    editor_version: version,
                    finish: MergeFinish {
                        result: MergeResult::Cancel,
                        content_modified: true,
                        lines: vec![text.into(), String::new()],
                        states: init
                            .progress
                            .as_ref()
                            .map(|p| p.states.clone())
                            .unwrap_or_default(),
                    },
                };
                after_merge_event(&state, &win, snapshot, event)
            };
            let path = dir.join("a.txt");
            let baseline = std::fs::read(&path).unwrap();
            let snapshot = || {
                (
                    git(&dir, &["show-ref", "--head"]),
                    git(&dir, &["ls-files", "--stage"]),
                    std::fs::read(&path).unwrap(),
                )
            };
            write(&dir, "a.txt", "outside editor\n");
            let before = snapshot();
            let result = save("first", MergeEvent::Progress).await;
            assert_eq!(snapshot(), before, "rebase={rebase}");
            assert!(result.is_err());
            std::fs::write(&path, &baseline).unwrap();
            for text in ["first", "second"] {
                save(text, MergeEvent::Progress).await.unwrap();
                assert_eq!(
                    std::fs::read(&path).unwrap(),
                    format!("{text}\n").as_bytes()
                );
                assert_eq!(git(&dir, &["ls-files", "--stage"]), before.1);
            }
            write(&dir, "a.txt", "outside again\n");
            let changed = snapshot();
            assert!(save("third", MergeEvent::Finish).await.is_err());
            assert_eq!(snapshot(), changed);

            // The bytes alone would match; the reviewed conflict is gone.
            if rebase {
                git(&dir, &["rebase", "--abort"]);
            }
            write(&dir, "a.txt", "second\n");
            if !rebase {
                git(&dir, &["add", "--", "a.txt"]);
            }
            let ended = snapshot();
            assert!(save("stale", MergeEvent::Finish).await.is_err());
            assert_eq!(snapshot(), ended);
        }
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
        let (init, version) = state
            .conflicts
            .open_editor(&session.session_id, "a.txt")
            .await
            .unwrap();
        let compare = || {
            state.conflicts.compare_editor(
                &session.session_id,
                &root,
                "a.txt",
                version,
                rebased_types::CompareMode::LeftRight,
                None,
            )
        };
        let snapshot = compare().unwrap();
        assert_eq!((snapshot.before, snapshot.after), ("MERGE:3", "MERGE:2"));
        assert!(init.left.contains("STASH") && init.right.contains("COMMITTED"));
        assert_panes(snapshot.diff(3), &init.left, &init.right);
        state.conflicts.end_session(&session.session_id);
        assert!(compare().is_err());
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

    #[tokio::test]
    async fn restarted_editor_acknowledges_clean_progress_and_rejects_stale_snapshots() {
        use rebased_types::IgnorePolicy;
        use test_support::{git, write};

        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.add(test_support::init_conflicted_repo("merge-editor-version"));
        write(&dir, "other.txt", "unrelated\n");
        let heads = git(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]);
        let index = git(&dir, &["ls-files", "--stage"]);
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let repo = state.repos.get(&root).unwrap();
        let svc = &state.conflicts;
        let id = svc.start_session(&repo, None).await.unwrap().session_id;
        let entry = entry(&id, &root, "a.txt", Some("dlg-ack"), false);
        let (init, first) = svc.open_editor(&id, "a.txt").await.unwrap();
        let progress = init.progress.unwrap();
        let mut settings = init.settings;
        assert_eq!(progress.states.len(), 1);
        let snapshot = |version, text: &str, dirty| -> MergeEditorSnapshot {
            parse_value(
                json!({
                    "editorVersion": version, "result": "CANCEL", "lines": [text, ""],
                    "states": progress.states, "contentModified": dirty,
                }),
                "merge.progress",
            )
            .unwrap()
        };
        let apply = |payload| after_merge_event(&state, &entry, payload, MergeEvent::Progress);
        let before = std::fs::read(dir.join("a.txt")).unwrap();
        assert!(apply(snapshot(first, "ignored", false))
            .await
            .unwrap()
            .rows
            .is_none());
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), before);
        apply(snapshot(first, "manual", true)).await.unwrap();
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"manual\n");

        // None -> Trim -> None before the debounce fires. All snapshots have
        // the same number of hunks; neither range nor policy alone proves freshness.
        settings.ignore = IgnorePolicy::Trim;
        let second = svc
            .save_editor_settings(&id, "a.txt", first, &settings)
            .unwrap();
        settings.ignore = IgnorePolicy::None;
        let third = svc
            .save_editor_settings(&id, "a.txt", second, &settings)
            .unwrap();
        assert_ne!(first, third);
        assert!(apply(snapshot(first, "late A", true)).await.is_err());
        assert!(apply(snapshot(second, "late B", true)).await.is_err());
        assert!(after_merge_event(
            &state,
            &entry,
            snapshot(first, "late close", true),
            MergeEvent::Finish
        )
        .await
        .is_err());
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"manual\n");
        let reset = apply(snapshot(third, &progress.lines[0], false))
            .await
            .unwrap();
        assert!(reset.rows.is_some());
        assert_eq!(
            std::fs::read(dir.join("a.txt")).unwrap(),
            init.base.as_bytes()
        );
        assert!(apply(snapshot(third, "ignored again", false))
            .await
            .unwrap()
            .rows
            .is_none());

        let (reopened, latest) = svc.open_editor(&id, "a.txt").await.unwrap();
        assert_ne!(third, latest);
        assert_eq!(reopened.progress.unwrap(), progress);
        assert!(apply(snapshot(third, "closed editor", true)).await.is_err());
        assert!(svc
            .save_editor_settings(&id, "a.txt", third, &settings)
            .is_err());
        apply(snapshot(latest, "new draft", true)).await.unwrap();
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"new draft\n");
        assert_eq!(
            std::fs::read(dir.join("other.txt")).unwrap(),
            b"unrelated\n"
        );
        assert_eq!(git(&dir, &["ls-files", "--stage"]), index);
        assert_eq!(git(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), heads);
    }

    #[tokio::test]
    async fn clean_restart_reopens_with_new_policy_without_rewriting_a_saved_result() {
        use rebased_types::IgnorePolicy::{None as All, Trim, Whitespace};
        use test_support::{commit_all, git, git_may_fail, write};
        use MergeEvent::{Finish, Progress};

        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.add(test_support::init_repo("merge-restart-policy"));
        let path = dir.join("a.txt");
        write(&dir, "a.txt", "edge\nsame\ninner space\nsame\nbase\n");
        commit_all(&dir, "base");
        git(&dir, &["checkout", "-b", "feature"]);
        write(&dir, "a.txt", "  edge\nsame\ninner   space\nsame\nright\n");
        commit_all(&dir, "feature");
        git(&dir, &["checkout", "main"]);
        write(&dir, "a.txt", " edge\nsame\ninner  space\nsame\nleft\n");
        commit_all(&dir, "main");
        assert!(git_may_fail(&dir, &["merge", "feature"]).contains("CONFLICT"));
        let heads = git(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]);
        let index = git(&dir, &["ls-files", "--stage"]);
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let repo = state.repos.get(&root).unwrap();
        let svc = &state.conflicts;
        let mut id = svc.start_session(&repo, None).await.unwrap().session_id;
        let (init, mut version) = svc.open_editor(&id, "a.txt").await.unwrap();
        let mut settings = init.settings;
        let original = init.progress.unwrap();
        assert_eq!(original.states.len(), 3);
        let snapshot = |editor_version, count, dirty| {
            let mut lines = original.lines.clone();
            if dirty {
                lines[0] = "discarded".into();
            }
            MergeEditorSnapshot {
                editor_version,
                finish: MergeFinish {
                    result: MergeResult::Cancel,
                    lines,
                    states: original.states[3 - count..].to_vec(),
                    content_modified: dirty,
                },
            }
        };
        let standalone = |id: &str| entry(id, &root, "a.txt", None, true);
        // First confirm discarding a typed draft. This saves base bytes under Trim.
        after_merge_event(
            &state,
            &standalone(&id),
            snapshot(version, 3, true),
            MergeEvent::Progress,
        )
        .await
        .unwrap();
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .starts_with("discarded"));
        let timestamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_234_567_890);
        let mut first = true;
        for (policy, count, debounce) in [(Trim, 2, true), (All, 3, false), (Trim, 2, true)] {
            let window = standalone(&id);
            let run = |payload, event| after_merge_event(&state, &window, payload, event);
            if policy == All {
                // A clean transition has already been acknowledged before Save and Close.
                settings.ignore = Whitespace;
                version = svc
                    .save_editor_settings(&id, "a.txt", version, &settings)
                    .unwrap();
                run(snapshot(version, 1, false), Progress).await.unwrap();
            }
            settings.ignore = policy;
            let next = svc
                .save_editor_settings(&id, "a.txt", version, &settings)
                .unwrap();
            assert!(run(snapshot(version, 3, true), Finish).await.is_err());
            if debounce {
                run(snapshot(next, count, false), Progress).await.unwrap();
            }
            assert!(
                run(snapshot(next, count, false), Finish)
                    .await
                    .unwrap()
                    .session_ended
            );
            assert_eq!(std::fs::read(&path).unwrap(), init.base.as_bytes());
            if first {
                std::fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(timestamp)
                    .unwrap();
                first = false;
            } else {
                assert_eq!(
                    std::fs::metadata(&path).unwrap().modified().unwrap(),
                    timestamp
                );
            }
            // A new session must read the durable checkpoint, not in-memory state
            // or the global default left by the last window.
            settings.ignore = Whitespace;
            svc.save_merge_settings(&settings).unwrap();
            id = svc.start_session(&repo, None).await.unwrap().session_id;
            let (reopened, fresh) = svc.open_editor(&id, "a.txt").await.unwrap();
            assert_eq!(reopened.settings.ignore, policy);
            let resumed = reopened.progress.unwrap();
            assert_eq!(resumed.lines, original.lines);
            assert_eq!(resumed.states, original.states[3 - count..]);
            assert!(!resumed.content_modified);
            version = fresh;
        }
        // Even a metadata-only transition must reject a changed worktree without closing.
        settings.ignore = All;
        let pending = svc
            .save_editor_settings(&id, "a.txt", version, &settings)
            .unwrap();
        write(&dir, "a.txt", "external edit\n");
        assert!(after_merge_event(
            &state,
            &standalone(&id),
            snapshot(pending, 3, false),
            Finish
        )
        .await
        .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"external edit\n");
        assert!(svc.session_snapshot(&id).await.is_ok());
        assert_eq!(git(&dir, &["ls-files", "--stage"]), index);
        assert_eq!(git(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), heads);
    }

    /// Replay the actual MergeApp toolbar expectations (toolbar.test.tsx)
    /// through the host, including a hand edit and confirmed Revert.
    #[tokio::test]
    async fn toolbar_checkpoints_leave_both_git_conflicts_unmerged() {
        use test_support::{commit_all, git, git_may_fail, write};

        #[derive(Deserialize)]
        struct Snapshot {
            button: String,
            text: String,
            resolved: Vec<i32>,
        }
        #[derive(Deserialize)]
        struct Fixture {
            base: String,
            left: String,
            right: String,
            actions: Vec<Snapshot>,
        }
        let Fixture {
            base,
            left,
            right,
            mut actions,
        } = serde_json::from_str(include_str!("../../../tests/fixtures/merge-toolbar.json"))
            .unwrap();
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.add(test_support::init_repo("merge-toolbar"));
        for (text, side) in [(&base, "base"), (&right, "feature"), (&left, "main")] {
            if side == "feature" {
                git(&dir, &["checkout", "-b", "feature"]);
            } else if side == "main" {
                git(&dir, &["checkout", "main"]);
            }
            write(&dir, "a.txt", text);
            write(&dir, "neighbor.txt", &format!("neighbor fixture\n{text}"));
            commit_all(&dir, side);
        }
        assert!(git_may_fail(&dir, &["merge", "feature"]).contains("CONFLICT"));
        let index = git(&dir, &["ls-files", "--stage"]);
        assert_eq!(git(&dir, &["ls-files", "-u"]).lines().count(), 6);
        let heads = git(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]);
        let neighbor = std::fs::read(dir.join("neighbor.txt")).unwrap();
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let repo = state.repos.get(&root).unwrap();
        let svc = &state.conflicts;
        let id = svc.start_session(&repo, None).await.unwrap().session_id;
        let window = entry(&id, &root, "a.txt", Some("dlg-toolbar"), false);
        let (init, editor_version) = svc.open_editor(&id, "a.txt").await.unwrap();
        assert_eq!(init.base, base);
        assert_eq!(init.left, left);
        assert_eq!(init.right, right);
        let original = init.progress.unwrap();
        assert_eq!(
            original.states.iter().map(|s| s.start).collect::<Vec<_>>(),
            [1, 3, 5, 7, 9]
        );
        // The five distinct Apply / modified Ignore snapshots from the
        // mounted gutter test. Ctrl and Meta intentionally produce the same wire.
        let mut replay = Vec::new();
        for (name, line, left, right) in [
            ("Apply Left", "left-1", true, false),
            ("Apply Right", "right-1", false, true),
            ("Modified Apply Left", "left-1", true, true),
            ("Modified Apply Right", "right-1", true, true),
            ("Modified Ignore", "base-1", true, true),
        ] {
            let mut states = original.states.clone();
            states[2].resolved_left = left;
            states[2].resolved_right = right;
            states[2].oneside = left != right;
            replay.push((name.to_owned(), base.replace("base-1", line), states));
        }
        let applied = actions.iter().find(|a| a.button == "Left").unwrap();
        actions.push(Snapshot {
            button: "manual edit".into(),
            text: format!("typed-{}", applied.text),
            resolved: applied.resolved.clone(),
        });
        actions.push(Snapshot {
            button: "Revert".into(),
            text: base,
            resolved: vec![],
        });
        for action in actions {
            let mut states = original.states.clone();
            for hunk in &mut states {
                let resolved = action.resolved.contains(&hunk.start);
                hunk.resolved_left = resolved;
                hunk.resolved_right = resolved;
            }
            replay.push((action.button, action.text, states));
        }
        for (button, text, states) in replay {
            let finish = MergeFinish {
                result: MergeResult::Cancel,
                lines: text.split('\n').map(String::from).collect(),
                states: states.clone(),
                content_modified: true,
            };
            let checkpoint = MergeEditorSnapshot {
                editor_version,
                finish,
            };
            let updated = after_merge_event(&state, &window, checkpoint, MergeEvent::Progress)
                .await
                .unwrap();
            assert!(!updated.session_ended, "{button}");
            let progress = svc
                .open_file_merge(&id, "a.txt")
                .await
                .unwrap()
                .progress
                .unwrap();
            assert_eq!(progress.states, states, "{button}");
            assert_eq!(progress.lines.join("\n"), text, "{button}");
            let (_, payload) = updated.rows.unwrap();
            let row = payload["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["path"] == "a.txt")
                .unwrap();
            assert_eq!(row["resolved"], false, "{button}");
            assert_eq!(payload["canFinish"], false);
            assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), text.as_bytes());
            assert_eq!(std::fs::read(dir.join("neighbor.txt")).unwrap(), neighbor);
            assert_eq!(git(&dir, &["ls-files", "--stage"]), index);
            assert_eq!(git(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), heads);
        }
        let mut settings = svc.merge_settings().unwrap();
        assert!(!settings.auto_apply);
        settings.auto_apply = true;
        svc.save_editor_settings(&id, "a.txt", editor_version, &settings)
            .unwrap();
        svc.end_session(&id);
        let fresh = svc.start_session(&repo, None).await.unwrap().session_id;
        let (reopened, _) = svc.open_editor(&fresh, "a.txt").await.unwrap();
        assert!(reopened.settings.auto_apply);
        let restored = reopened.progress.unwrap();
        assert_eq!(restored.lines, original.lines);
        assert_eq!(restored.states, original.states);
        let old_working = [
            std::fs::read(dir.join("a.txt")).unwrap(),
            std::fs::read(dir.join("neighbor.txt")).unwrap(),
        ];
        let old_index = std::fs::read(repo.git_dir().join("index")).unwrap();
        let (new_file, _) = svc.open_editor(&fresh, "neighbor.txt").await.unwrap();
        assert!(new_file.settings.auto_apply);
        assert!(
            new_file.progress.is_none(),
            "a fresh file needs to enable the auto-apply baseline"
        );
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), old_working[0]);
        assert_eq!(
            std::fs::read(dir.join("neighbor.txt")).unwrap(),
            old_working[1]
        );
        assert_eq!(
            std::fs::read(repo.git_dir().join("index")).unwrap(),
            old_index
        );
        assert_eq!(git(&dir, &["rev-parse", "HEAD", "MERGE_HEAD"]), heads);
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
            initial(resolved_finish(&state, &session.session_id, "a.txt").await),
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
        let finished = after_merge_event(&state, &entry, initial(result), MergeEvent::Finish)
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

    #[tokio::test]
    async fn standalone_finish_stages_only_the_literal_reviewed_conflict() {
        use test_support::{commit_all, git, git_may_fail, isolated, write};
        if !isolated(
            "handlers::merge::tests::standalone_finish_stages_only_the_literal_reviewed_conflict",
        ) {
            return;
        }
        const FILE: &str = "selected[1].txt";
        const NEIGHBOR: &str = "selected1.txt";
        let mut cleanup = test_support::Cleanup::new();
        let a = cleanup.repo("merge-exact-a");
        let b = cleanup.repo("merge-exact-b");
        for dir in [&a, &b] {
            write(dir, FILE, "base conflict\n");
            write(dir, NEIGHBOR, "neighbor HEAD\n");
            commit_all(dir, "base");
            write(dir, NEIGHBOR, "neighbor staged\n");
            git(dir, &["add", "--", NEIGHBOR]);
            write(dir, NEIGHBOR, "neighbor worktree\n");
        }
        git(&b, &["stash", "push", "-m", "preserve neighbor edits"]);
        git(&b, &["switch", "-c", "side"]);
        write(&b, FILE, "other side\n");
        commit_all(&b, "side");
        git(&b, &["switch", "main"]);
        write(&b, FILE, "main side\n");
        commit_all(&b, "main");
        assert!(git_may_fail(&b, &["merge", "side"]).contains("CONFLICT"));
        write(&b, NEIGHBOR, "neighbor staged\n");
        git(&b, &["add", "--", NEIGHBOR]);
        write(&b, NEIGHBOR, "neighbor worktree\n");

        let state = test_state();
        for dir in [&a, &b] {
            state.repos.open(dir).await.unwrap().unwrap();
        }
        state.set_active_root(a.to_str().map(str::to_owned));
        let root = b.canonicalize().unwrap().to_string_lossy().into_owned();
        let repo = state.repos.get(&root).unwrap();
        let session = state.conflicts.start_session(&repo, None).await.unwrap();
        let win = entry(&session.session_id, &root, FILE, None, true);
        state
            .conflicts
            .validate_manual_merge_file(&session.session_id, FILE)
            .await
            .unwrap();
        let (init, editor_version) = state
            .conflicts
            .open_editor(&session.session_id, FILE)
            .await
            .unwrap();
        let original_a = [
            std::fs::read(a.join(".git/index")).unwrap(),
            std::fs::read(a.join(FILE)).unwrap(),
            std::fs::read(a.join(NEIGHBOR)).unwrap(),
        ];
        let heads = git(&b, &["rev-parse", "HEAD", "MERGE_HEAD"]);
        let neighbor = git(&b, &["ls-files", "--stage", "--", NEIGHBOR]);
        let finish = MergeEditorSnapshot {
            editor_version,
            finish: MergeFinish {
                result: MergeResult::Resolved,
                lines: vec!["reviewed result".into(), String::new()],
                states: init.progress.unwrap().states,
                content_modified: true,
            },
        };
        // Check the write-to-stage boundary without reliance on an OS race:
        // a later external edit or substitution is refused before staging.
        state
            .conflicts
            .save_editor_progress(
                &session.session_id,
                FILE,
                finish.finish.clone(),
                editor_version,
                false,
            )
            .await
            .unwrap();
        let index = std::fs::read(b.join(".git/index")).unwrap();
        write(&b, FILE, "external writer\n");
        assert!(state
            .conflicts
            .stage_editor_result(&session.session_id, FILE, editor_version)
            .await
            .is_err());
        assert_eq!(std::fs::read(b.join(FILE)).unwrap(), b"external writer\n");
        assert_eq!(std::fs::read(b.join(".git/index")).unwrap(), index);
        std::fs::remove_file(b.join(FILE)).unwrap();
        write(&b, &format!("{FILE}/child.txt"), "unrelated child\n");
        assert!(state
            .conflicts
            .stage_editor_result(&session.session_id, FILE, editor_version)
            .await
            .is_err());
        assert_eq!(
            std::fs::read(b.join(FILE).join("child.txt")).unwrap(),
            b"unrelated child\n"
        );
        assert_eq!(std::fs::read(b.join(".git/index")).unwrap(), index);
        assert!(state
            .conflicts
            .session_snapshot(&session.session_id)
            .await
            .is_ok());
        std::fs::remove_dir_all(b.join(FILE)).unwrap();
        write(&b, FILE, "reviewed result\n");

        let outcome = after_merge_event(&state, &win, finish, MergeEvent::Finish)
            .await
            .unwrap();
        assert!(outcome.session_ended);
        assert_eq!(
            git(&b, &["show", &format!(":0:{FILE}")]),
            "reviewed result\n"
        );
        assert_eq!(std::fs::read(b.join(FILE)).unwrap(), b"reviewed result\n");
        assert_eq!(git(&b, &["ls-files", "--stage", "--", NEIGHBOR]), neighbor);
        assert_eq!(
            std::fs::read(b.join(NEIGHBOR)).unwrap(),
            b"neighbor worktree\n"
        );
        assert_eq!(git(&b, &["rev-parse", "HEAD", "MERGE_HEAD"]), heads);
        assert_eq!(
            [
                std::fs::read(a.join(".git/index")).unwrap(),
                std::fs::read(a.join(FILE)).unwrap(),
                std::fs::read(a.join(NEIGHBOR)).unwrap(),
            ],
            original_a
        );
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
        let checkpoint = after_merge_event(&state, &entry, initial(draft), MergeEvent::Progress)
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
        let followup = after_merge_event(&state, &entry, initial(finish), MergeEvent::Finish)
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
        let followup = after_merge_event(
            &state,
            &entry,
            initial(finish("CANCEL")),
            MergeEvent::Finish,
        )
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
            editor_version: 42,
            settings: MergeSettings {
                highlight: rebased_types::HighlightMode::Words,
                ignore: rebased_types::IgnorePolicy::Trim,
                sync_scroll: true,
                auto_apply: false,
                collapse_unchanged: true,
            },
        })
        .unwrap();
        assert_eq!(value["editorVersion"], 42);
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
            editor_version: 42,
            result: Some(String::new()),
        })
        .unwrap();
        assert_eq!(value["mode"], "base-result");
        assert_eq!(value["editorVersion"], 42);
        assert_eq!(value["result"], "");
        assert!(serde_json::from_value::<MergeCompareParams>(
            serde_json::json!({"mode":"nope","editorVersion":42})
        )
        .is_err());
    }
}
