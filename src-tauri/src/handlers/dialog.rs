//! `dialog:<dialogId>` scope: submit / cancel / interactive dialog methods,
//! plus the backend-driven Conflicts dialog used by `commit.resolveConflicts`,
//! `commit.mergeConflict` and the ops namespace.

use std::sync::Arc;

use rebased_core::conflicts::{ConflictKind, ConflictRow, ConflictSessionSnapshot, SideStatus};
use rebased_types::merge::Side;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager, State};

use crate::dialog_host::{self, emit_typed_to, DialogMethods, DialogStep};
use crate::errors::{invalid, not_found, str_field, str_list_field, unknown_method};
use crate::handlers::{require_repo, split_change_key};
use crate::rpc::RpcError;
use crate::windows::{self, MAIN_WINDOW};
use crate::AppState;

/// What a `dialog:<dialogId>` call produced.
#[derive(Debug, Clone, PartialEq)]
pub enum DialogCall {
    /// The dialog was resolved (`submit` / `cancel` / `close`).
    Resolved,
    /// The dialog stays open and the webview gets `null`.
    Ignored,
    /// A sub-method's return value.
    Value(Value),
}

/// Dispatches `dialog:<dialogId>`.
pub async fn dispatch(
    _app: &AppHandle,
    state: &AppState,
    dialog_id: &str,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    let params = params.unwrap_or(Value::Null);
    match call_core(state, dialog_id, method, params).await? {
        DialogCall::Value(value) => Ok(value),
        DialogCall::Resolved | DialogCall::Ignored => Ok(Value::Null),
    }
}

/// The Tauri-free routing core of the dialog scope (unit-tested).
pub async fn call_core(
    state: &AppState,
    dialog_id: &str,
    method: &str,
    params: Value,
) -> Result<DialogCall, RpcError> {
    let host = Arc::clone(&state.dialogs);
    if !host.is_pending(dialog_id) {
        return Err(not_found(format!("no open dialog: {dialog_id}")));
    }
    match method {
        // Esc / the window's close button: resolve as cancelled.
        "cancel" => {
            host.resolve(dialog_id, None);
            Ok(DialogCall::Resolved)
        }
        // Interactive dialogs close themselves through `close`; run the
        // handler's cleanup, then cancel the outcome.
        "close" => {
            if let Some(handler) = host.methods(dialog_id) {
                let _ = handler(dialog_id.to_string(), "close".into(), params).await;
            }
            host.resolve(dialog_id, None);
            Ok(DialogCall::Resolved)
        }
        "submit" => match host.methods(dialog_id) {
            Some(handler) => {
                match handler(dialog_id.to_string(), "submit".into(), params.clone()).await? {
                    DialogStep::Resolve(value) => {
                        host.resolve(dialog_id, Some(value));
                        Ok(DialogCall::Resolved)
                    }
                    DialogStep::ResolveCancel => {
                        host.resolve(dialog_id, None);
                        Ok(DialogCall::Resolved)
                    }
                    // Validation failed / handled inline: the dialog stays open.
                    DialogStep::KeepOpen | DialogStep::Reply(_) => Ok(DialogCall::Ignored),
                }
            }
            // Static dialogs resolve with the submitted payload as-is.
            None => {
                host.resolve(dialog_id, Some(params));
                Ok(DialogCall::Resolved)
            }
        },
        other => match host.methods(dialog_id) {
            Some(handler) => match handler(dialog_id.to_string(), other.to_string(), params).await?
            {
                DialogStep::Reply(value) => Ok(DialogCall::Value(value)),
                DialogStep::Resolve(value) => {
                    host.resolve(dialog_id, Some(value));
                    Ok(DialogCall::Value(Value::Null))
                }
                DialogStep::ResolveCancel => {
                    host.resolve(dialog_id, None);
                    Ok(DialogCall::Value(Value::Null))
                }
                DialogStep::KeepOpen => Ok(DialogCall::Value(Value::Null)),
            },
            None => Err(unknown_method(&format!("dialog:{dialog_id}"), other)),
        },
    }
}

/// A dialog whose `submit` runs an operation before resolving: the
/// operation's failure rejects the `submit` call (the webview keeps the
/// dialog open and shows the error), success resolves the dialog.
pub fn submit_operation<F, Fut>(operation: F) -> DialogMethods
where
    F: Fn(Value) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<Value, RpcError>> + Send + 'static,
{
    let operation = Arc::new(operation);
    Arc::new(move |_dialog_id, method, params| {
        if method != "submit" {
            return Box::pin(async { Ok(DialogStep::KeepOpen) });
        }
        let operation = Arc::clone(&operation);
        Box::pin(async move { Ok(DialogStep::Resolve(operation(params).await?)) })
    })
}

// ---------------------------------------------------------------- conflicts

pub(super) async fn prepare_conflicts_dialog(
    state: &AppState,
    root: &str,
) -> Result<(String, Value), RpcError> {
    if root.trim().is_empty() {
        return Err(invalid("Select a repository to resolve conflicts"));
    }
    let (_, repo) = require_repo(state, Some(root.to_string()))?;
    let snapshot = state.conflicts.start_session(&repo, None).await?;
    let payload = snapshot_payload(state, &snapshot);
    Ok((snapshot.session_id, payload))
}

/// Starts an iterative Conflicts session for `root` and opens the
/// `commit.conflicts` dialog in the background (fire-and-forget: the ops
/// call returns while the user resolves). Returns the dialog session id.
pub async fn start_conflicts_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
) -> Result<String, RpcError> {
    let (session_id, payload) = prepare_conflicts_dialog(state, root).await?;
    let methods = conflicts_methods(app, &session_id);
    let dialog_app = app.clone();
    let host = Arc::clone(&state.dialogs);
    let dialog_session = session_id.clone();
    tauri::async_runtime::spawn(async move {
        let _ = dialog_host::show_dialog(
            &dialog_app,
            &host,
            "commit.conflicts",
            payload,
            Some(methods),
        )
        .await;
        let state = dialog_app.state::<AppState>();
        end_conflict_dialog(&state, &dialog_session);
        // The finished operation changes the workbench state.
        let _ = crate::handlers::commit::broadcast_state(&dialog_app, &state).await;
        crate::handlers::app::broadcast_repos(&dialog_app, &state);
        if let Ok(branches) = crate::handlers::branches::build_state(&state).await {
            let _ = tauri_specta::Event::emit(
                &crate::handlers::branches::BranchesStateEvent { state: branches },
                &dialog_app,
            );
        }
    });
    Ok(session_id)
}

pub(super) fn end_conflict_dialog(state: &AppState, dialog_session: &str) {
    // Keep the conflict session alive if a 3-way merge window opened from
    // this dialog is still active; `on_merge_window_destroyed` ends it later.
    let keep_session = state
        .merge_windows
        .lock()
        .expect("merge windows")
        .has_session(dialog_session);
    if !keep_session {
        state.conflicts.end_session(dialog_session);
    }
}

/// Opens the Conflicts dialog for every open repository that still has
/// conflicts; returns the number of sessions started.
pub async fn start_conflicts_for_open_repos(
    app: &AppHandle,
    state: &AppState,
) -> Result<usize, RpcError> {
    let mut started = 0usize;
    for repo in state.repos.repositories() {
        let root = repo.root().to_string_lossy().into_owned();
        if !repo.status().conflicts.is_empty() {
            start_conflicts_dialog(app, state, &root).await?;
            started += 1;
        }
    }
    Ok(started)
}

/// Starts a session for `root` when the last operation left conflicts, then
/// opens the dialog. Returns whether a session was started.
pub async fn open_conflicts_if_any(
    app: &AppHandle,
    state: &AppState,
    root: &str,
) -> Result<bool, RpcError> {
    let (_, repo) = require_repo(state, Some(root.to_string()))?;
    // Callers invoke this right after running a raw Git command without
    // refreshing `repo`, so pull fresh status before checking for conflicts.
    let _ = repo.refresh().await;
    if repo.status().conflicts.is_empty() {
        return Ok(false);
    }
    start_conflicts_dialog(app, state, root).await?;
    Ok(true)
}

/// The `commit.conflicts` dialog methods (`rows` / `open` / `accept` /
/// `acceptAndFinish` / `revert` / `resolveAutomatically` / `close`).
pub fn conflicts_methods(app: &AppHandle, session_id: &str) -> DialogMethods {
    let app = app.clone();
    let session_id = session_id.to_string();
    Arc::new(move |dialog_id, method, params| {
        let app = app.clone();
        let session_id = session_id.clone();
        Box::pin(async move {
            let state = app.state::<AppState>();
            let emit_rows = |payload: &Value| {
                emit_typed_to(
                    &app,
                    MAIN_WINDOW,
                    &DialogRowsEvent {
                        dialog_id: dialog_id.clone(),
                        rows: payload.clone(),
                    },
                );
            };
            let paths = |params: &Value| -> Vec<String> {
                str_list_field(params, "keys")
                    .iter()
                    .filter_map(|key| split_change_key(key).map(|(_, path)| path))
                    .collect()
            };
            match method.as_str() {
                // No submit-based flow: the dialog closes through
                // `acceptAndFinish` / `close`.
                "submit" => Ok(DialogStep::KeepOpen),
                "close" => Ok(DialogStep::KeepOpen),
                "rows" => {
                    let snapshot = state.conflicts.session_snapshot(&session_id).await?;
                    let payload = snapshot_payload(&state, &snapshot);
                    emit_rows(&payload);
                    Ok(DialogStep::Reply(payload))
                }
                "open" => {
                    let snapshot = state.conflicts.session_snapshot(&session_id).await?;
                    let open_paths = paths(&params);
                    validate_manual_merge_paths(&snapshot.rows, &open_paths)?;
                    for path in open_paths {
                        // The window is linked to this dialog: every saved
                        // checkpoint refreshes its `rows` (resolved state and
                        // the `Accept and Finish` button).
                        windows::open_merge_window(
                            &app,
                            &state,
                            &session_id,
                            &snapshot.root,
                            &path,
                            Some(&dialog_id),
                            false,
                        )
                        .await?;
                    }
                    Ok(DialogStep::KeepOpen)
                }
                "accept" => {
                    let result = accept_conflict_rows(&state, &session_id, &params).await;
                    // A later Git refusal must not leave earlier changes hidden.
                    let refreshed = refresh_rows(&state, &session_id, &emit_rows).await;
                    result?;
                    refreshed?;
                    Ok(DialogStep::KeepOpen)
                }
                "revert" => {
                    let result = revert_conflict_rows(&state, &session_id, &params).await;
                    let refreshed = refresh_rows(&state, &session_id, &emit_rows).await;
                    result?;
                    refreshed?;
                    Ok(DialogStep::KeepOpen)
                }
                "resolveAutomatically" => {
                    let result = resolve_simple_rows(&state, &session_id).await;
                    // A concurrent edit may stop a later guarded write after
                    // an earlier file was saved. Refresh without masking the error.
                    let refreshed = refresh_rows(&state, &session_id, &emit_rows).await;
                    result?;
                    refreshed?;
                    Ok(DialogStep::KeepOpen)
                }
                "acceptAndFinish" => finish_conflict_rows(&state, &session_id).await,
                other => Err(unknown_method(&format!("dialog:{dialog_id}"), other)),
            }
        })
    })
}

/// The dialog is scoped to a single session. Validate the entire request
/// against fresh unresolved rows before discarding any part of a change key.
pub(super) async fn accept_conflict_rows(
    state: &AppState,
    session_id: &str,
    params: &Value,
) -> Result<(), RpcError> {
    let stale = || invalid("The selected conflicts changed. Refresh the Conflicts dialog.");
    let request: DialogConflictsAcceptParams =
        serde_json::from_value(params.clone()).map_err(|_| stale())?;
    let snapshot = state.conflicts.session_snapshot(session_id).await?;
    let paths = selected_conflicts(state, &snapshot, &request.keys, |r| !r.resolved)?;
    let side = if request.yours {
        Side::Left
    } else {
        Side::Right
    };
    state
        .conflicts
        .accept_side_quick(session_id, &paths, side)
        .await?;
    Ok(())
}

fn selected_conflicts<'a>(
    state: &AppState,
    snapshot: &ConflictSessionSnapshot,
    keys: &'a [String],
    eligible: impl Fn(&ConflictRow) -> bool,
) -> Result<Vec<&'a str>, RpcError> {
    let stale = || invalid("The selected conflicts changed. Refresh the Conflicts dialog.");
    if keys.is_empty() || state.repos.get(&snapshot.root).is_none() {
        return Err(stale());
    }
    let mut available: std::collections::HashSet<_> = snapshot
        .rows
        .iter()
        .filter(|row| eligible(row))
        .map(|row| row.path.as_str())
        .collect();
    let mut paths = Vec::with_capacity(keys.len());
    {
        let windows = state.merge_windows.lock().expect("merge windows");
        for key in keys {
            let (root, path) = key.split_once('\0').ok_or_else(stale)?;
            if root != snapshot.root || !available.remove(path) {
                return Err(stale());
            }
            if windows.has_file(root, path) {
                return Err(invalid(format!(
                    "Close the Merge window for {path} before modifying the resolution."
                )));
            }
            paths.push(path);
        }
    }
    Ok(paths)
}

pub(super) async fn revert_conflict_rows(
    state: &AppState,
    session_id: &str,
    params: &Value,
) -> Result<(), RpcError> {
    let request: DialogConflictsPathsParams = serde_json::from_value(params.clone())
        .map_err(|_| invalid("Select the conflicts to revert."))?;
    let snapshot = state.conflicts.session_snapshot(session_id).await?;
    let paths = selected_conflicts(state, &snapshot, &request.keys, |r| {
        r.badge.is_some_and(|(n, _)| n > 0)
    })?;
    state
        .conflicts
        .revert_resolution(session_id, &paths)
        .await?;
    Ok(())
}

async fn idle_conflicts(
    state: &AppState,
    session_id: &str,
) -> Result<ConflictSessionSnapshot, RpcError> {
    let snapshot = state.conflicts.session_snapshot(session_id).await?;
    if state.repos.get(&snapshot.root).is_none() {
        return Err(invalid("The repository is no longer open."));
    }
    let windows = state.merge_windows.lock().expect("merge windows");
    if snapshot
        .rows
        .iter()
        .any(|row| windows.has_file(&snapshot.root, &row.path))
    {
        return Err(invalid(
            "Close the active Merge window before changing these conflicts.",
        ));
    }
    Ok(snapshot)
}

pub(super) async fn resolve_simple_rows(
    state: &AppState,
    session_id: &str,
) -> Result<(), RpcError> {
    idle_conflicts(state, session_id).await?;
    state.conflicts.resolve_all_simple(session_id).await?;
    Ok(())
}

pub(super) async fn finish_conflict_rows(
    state: &AppState,
    session_id: &str,
) -> Result<DialogStep, RpcError> {
    let snapshot = idle_conflicts(state, session_id).await?;
    if !snapshot.can_finish {
        return Err(invalid("Resolve the remaining conflicts before finishing."));
    }
    let outcome = state.conflicts.accept_and_finish(session_id).await?;
    if outcome.remaining_conflicts != 0 {
        return Err(invalid(
            "Some conflicts remain. Close and reopen Conflicts.",
        ));
    }
    Ok(DialogStep::ResolveCancel)
}

fn validate_manual_merge_paths(rows: &[ConflictRow], paths: &[String]) -> Result<(), RpcError> {
    if paths.is_empty() {
        return Err(invalid("Select a file to resolve manually."));
    }
    for path in paths {
        let row = rows
            .iter()
            .find(|row| row.path == *path)
            .ok_or_else(|| invalid(format!("{path} no longer has a conflict to resolve.")))?;
        if row.kind != ConflictKind::Text || !row.mergeable {
            return Err(invalid(format!(
                "Cannot resolve {path} in the three-way editor. Accept a side instead."
            )));
        }
    }
    Ok(())
}

async fn refresh_rows<F>(state: &AppState, session_id: &str, emit: &F) -> Result<(), RpcError>
where
    F: Fn(&Value),
{
    let snapshot = state.conflicts.session_snapshot(session_id).await?;
    let payload = snapshot_payload(state, &snapshot);
    emit(&payload);
    Ok(())
}

/// Wire payload of the `commit.conflicts` dialog (`Payload` of
/// `web/src/dialog/dialogs/commit/conflictsDialog.tsx`).
pub fn snapshot_payload(state: &AppState, snapshot: &ConflictSessionSnapshot) -> Value {
    let repo_name = state
        .repos
        .get(&snapshot.root)
        .map(|r| r.name().to_string())
        .unwrap_or_else(|| {
            snapshot
                .root
                .rsplit('/')
                .next()
                .unwrap_or(&snapshot.root)
                .to_string()
        });
    let rows: Vec<Value> = snapshot
        .rows
        .iter()
        .map(|row| conflict_row_payload(&snapshot.root, &repo_name, row))
        .collect();
    json!({
        "rows": rows,
        "text": snapshot.text,
        "yours": snapshot.yours,
        "theirs": snapshot.theirs,
        "showResolvedGroup": snapshot.show_resolved_group,
        "status": snapshot.status,
        "allResolvedAndReviewed": snapshot.all_resolved_and_reviewed,
        "canFinish": snapshot.can_finish,
        "canResolveAutomatically": snapshot.can_resolve_automatically,
        "busy": false,
    })
}

fn conflict_row_payload(root: &str, repo_name: &str, row: &ConflictRow) -> Value {
    json!({
        // The dialog addresses rows by the same `${root}\0${path}` keys the
        // commit namespace uses.
        "key": format!("{root}\u{0}{}", row.path),
        "root": root,
        "repoName": repo_name,
        "path": row.path,
        "kind": kind_name(row.kind),
        "yours": side_name(row.yours),
        "theirs": side_name(row.theirs),
        "badge": row.badge.map(|(resolved, total)| json!({
            "resolved": resolved,
            "total": total,
        })),
        "resolved": row.resolved,
        "mergeable": row.mergeable,
        "reviewed": row.reviewed,
    })
}

fn kind_name(kind: ConflictKind) -> &'static str {
    match kind {
        ConflictKind::Text => "text",
        ConflictKind::Binary => "binary",
        ConflictKind::DeletedModified => "deletedModified",
    }
}

fn side_name(side: SideStatus) -> &'static str {
    match side {
        SideStatus::Deleted => "deleted",
        SideStatus::Modified => "modified",
    }
}

/// Free-text prompt reusing the `log.newCommitMessage` editor (the only
/// multi-line text dialog in the frozen registry). Returns the submitted
/// text, `None` on cancel.
pub async fn input_message(
    app: &AppHandle,
    state: &AppState,
    label: &str,
    initial: &str,
    ok_text: &str,
) -> Result<Option<String>, RpcError> {
    let props = json!({ "label": label, "message": initial, "okText": ok_text });
    let outcome =
        dialog_host::show_dialog(app, &state.dialogs, "log.newCommitMessage", props, None).await?;
    Ok(outcome.and_then(|value| str_field(&value, "message")))
}

/// Builds a `confirm` dialog payload (`web/src/dialog/dialogs/confirm.tsx`).
pub fn confirm_props(
    title: &str,
    message: &str,
    buttons: &[(&str, bool)],
    details: Option<&str>,
) -> Value {
    let buttons: Vec<Value> = buttons
        .iter()
        .map(|(id, primary)| json!({ "id": id, "label": id, "primary": primary }))
        .collect();
    json!({
        "title": title,
        "message": message,
        "buttons": buttons,
        "details": details,
        "checkbox": Value::Null,
    })
}

/// Submits a static dialog and reads the chosen button id.
pub fn chosen_button(value: &Value) -> Option<String> {
    value
        .get("button")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Rejects an empty selection with the stable `invalid` code.
pub fn require_keys(params: &Value, context: &str) -> Result<Vec<String>, RpcError> {
    let keys = str_list_field(params, "keys");
    if keys.is_empty() {
        return Err(invalid(format!("{context}: no files selected")));
    }
    Ok(keys)
}

// ---------------------------------------------------------------- Stage 2 typed commands & events

/// Typed Stage-2 counterpart of the `dialog:<dialogId>` / `rows` event
/// (Conflicts dialog rows, refreshed after every merge checkpoint). `rows` is
/// the polymorphic snapshot payload, kept as a controlled `serde_json::Value`
/// (Plan B).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct DialogRowsEvent {
    pub dialog_id: String,
    pub rows: Value,
}

async fn call(
    app: &AppHandle,
    state: &AppState,
    dialog_id: &str,
    method: &str,
    params: &impl Serialize,
) -> Result<Value, RpcError> {
    let value = serde_json::to_value(params)
        .map_err(|e| RpcError::new("unknown", format!("params serialization failed: {e}")))?;
    dispatch(app, state, dialog_id, method, Some(value)).await
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DialogConflictsPathsParams {
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DialogConflictsAcceptParams {
    pub keys: Vec<String>,
    pub yours: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DialogStashRootParams {
    pub root: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DialogStashDropParams {
    pub root: String,
    #[serde(rename = "ref")]
    pub ref_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DialogStashViewParams {
    pub root: String,
    pub hash: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DialogCreatePatchBrowseFileParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub path: Option<String>,
}

/// Required only for the Push dialog, which shares the rebase file commands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub struct PushPreviewGeneration {
    pub target: u32,
    pub selection: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DialogRebaseCommitChangesParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    pub hashes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub push_preview: Option<PushPreviewGeneration>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DialogRebaseShowDiffParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    pub change: rebased_types::Change,
    pub hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub push_preview: Option<PushPreviewGeneration>,
}

/// Generic `dialog:<dialogId>` resolver — Esc / the window's close button.
#[tauri::command]
#[specta::specta]
pub async fn dialog_cancel(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
) -> Result<(), RpcError> {
    call(&app, state.inner(), &dialog_id, "cancel", &())
        .await
        .map(|_| ())
}

/// Generic `dialog:<dialogId>` close — runs the handler's cleanup, then
/// cancels the outcome. `params` is a controlled `Value` (Plan B).
#[tauri::command]
#[specta::specta]
pub async fn dialog_close(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    params: Option<Value>,
) -> Result<(), RpcError> {
    dispatch(&app, state.inner(), &dialog_id, "close", params)
        .await
        .map(|_| ())
}

/// Generic `dialog:<dialogId>` submit. The payload stays a controlled
/// `serde_json::Value` (Plan B: static vs. interactive dialogs differ).
#[tauri::command]
#[specta::specta]
pub async fn dialog_submit(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    payload: Value,
) -> Result<Value, RpcError> {
    dispatch(&app, state.inner(), &dialog_id, "submit", Some(payload)).await
}

/// Typed bridge to the per-dialog method router (custom dialog methods whose
/// shape is not one of the dedicated commands below).
#[tauri::command]
#[specta::specta]
pub async fn dialog_method(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    method: String,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    dispatch(&app, state.inner(), &dialog_id, &method, params).await
}

// ---- `commit.conflicts` dialog ----

#[tauri::command]
#[specta::specta]
pub async fn dialog_conflicts_open(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    params: DialogConflictsPathsParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), &dialog_id, "open", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn dialog_conflicts_accept(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    params: DialogConflictsAcceptParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), &dialog_id, "accept", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn dialog_conflicts_revert(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    params: DialogConflictsPathsParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), &dialog_id, "revert", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn dialog_conflicts_resolve_automatically(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
) -> Result<(), RpcError> {
    call(&app, state.inner(), &dialog_id, "resolveAutomatically", &())
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn dialog_conflicts_accept_and_finish(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
) -> Result<(), RpcError> {
    call(&app, state.inner(), &dialog_id, "acceptAndFinish", &())
        .await
        .map(|_| ())
}

// ---- `commit.unstash` / stash dialog ----

#[tauri::command]
#[specta::specta]
pub async fn dialog_stash_list(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    params: DialogStashRootParams,
) -> Result<Value, RpcError> {
    call(&app, state.inner(), &dialog_id, "list", &params).await
}

#[tauri::command]
#[specta::specta]
pub async fn dialog_stash_drop(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    params: DialogStashDropParams,
) -> Result<Value, RpcError> {
    call(&app, state.inner(), &dialog_id, "drop", &params).await
}

#[tauri::command]
#[specta::specta]
pub async fn dialog_stash_clear(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    params: DialogStashRootParams,
) -> Result<Value, RpcError> {
    call(&app, state.inner(), &dialog_id, "clear", &params).await
}

#[tauri::command]
#[specta::specta]
pub async fn dialog_stash_view(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    params: DialogStashViewParams,
) -> Result<Value, RpcError> {
    call(&app, state.inner(), &dialog_id, "view", &params).await
}

// ---- `commit.createPatch` dialog ----

#[tauri::command]
#[specta::specta]
pub async fn dialog_create_patch_browse_file(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    params: DialogCreatePatchBrowseFileParams,
) -> Result<Value, RpcError> {
    call(&app, state.inner(), &dialog_id, "browseFile", &params).await
}

#[tauri::command]
#[specta::specta]
pub async fn dialog_create_patch_browse_dir(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
) -> Result<Value, RpcError> {
    call(&app, state.inner(), &dialog_id, "browseDir", &()).await
}

// ---- `ops.interactiveRebase` dialog ----

#[tauri::command]
#[specta::specta]
pub async fn dialog_rebase_commit_changes(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    params: DialogRebaseCommitChangesParams,
) -> Result<Value, RpcError> {
    call(&app, state.inner(), &dialog_id, "commitChanges", &params).await
}

#[tauri::command]
#[specta::specta]
pub async fn dialog_rebase_show_diff(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    params: DialogRebaseShowDiffParams,
) -> Result<Value, RpcError> {
    call(&app, state.inner(), &dialog_id, "showDiff", &params).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialog_host::DialogHost;
    use crate::test_state;

    #[tokio::test]
    async fn conflict_rows_use_commit_change_keys() {
        let state = test_state();
        // A minimal snapshot with one text row; the mapping is pure.
        let snapshot = ConflictSessionSnapshot {
            session_id: "s1".into(),
            root: "/repo".into(),
            text: "Merging".into(),
            yours: "Yours".into(),
            theirs: "Theirs".into(),
            rows: vec![ConflictRow {
                path: "src/a.rs".into(),
                kind: ConflictKind::Text,
                yours: SideStatus::Modified,
                theirs: SideStatus::Deleted,
                badge: Some((1, 3)),
                resolved: false,
                mergeable: true,
                reviewed: true,
            }],
            show_resolved_group: false,
            status: String::new(),
            all_resolved_and_reviewed: false,
            can_finish: false,
            can_resolve_automatically: true,
        };
        let payload = snapshot_payload(&state, &snapshot);
        assert_eq!(payload["rows"][0]["key"], "/repo\u{0}src/a.rs");
        assert_eq!(payload["rows"][0]["kind"], "text");
        assert_eq!(payload["rows"][0]["yours"], "modified");
        assert_eq!(payload["rows"][0]["theirs"], "deleted");
        assert_eq!(payload["rows"][0]["badge"]["total"], 3);
        assert_eq!(payload["rows"][0]["repoName"], "repo");
        assert_eq!(payload["busy"], false);
        assert_eq!(payload["canResolveAutomatically"], true);
    }

    #[test]
    fn manual_merge_preflights_all_paths_before_opening_any_window() {
        let row = |path: &str, kind, mergeable| ConflictRow {
            path: path.into(),
            kind,
            yours: SideStatus::Modified,
            theirs: SideStatus::Modified,
            badge: None,
            resolved: false,
            mergeable,
            reviewed: false,
        };
        let rows = [
            row("text.txt", ConflictKind::Text, true),
            row("binary.dat", ConflictKind::Binary, true),
            row("deleted.txt", ConflictKind::DeletedModified, false),
        ];
        assert!(validate_manual_merge_paths(&rows, &["text.txt".into()]).is_ok());
        assert!(validate_manual_merge_paths(&rows, &[]).is_err());
        for path in ["binary.dat", "deleted.txt", "already-resolved.txt"] {
            assert!(validate_manual_merge_paths(&rows, &["text.txt".into(), path.into()]).is_err());
        }
    }

    #[tokio::test]
    async fn submit_resolves_static_dialogs() {
        let state = test_state();
        let (id, rx) = state.dialogs.open("confirm", None);
        let call = call_core(&state, &id, "submit", json!({ "button": "ok" }))
            .await
            .unwrap();
        assert_eq!(call, DialogCall::Resolved);
        assert_eq!(rx.await.unwrap(), Some(json!({ "button": "ok" })));
        assert!(!state.dialogs.is_pending(&id));
    }

    #[tokio::test]
    async fn cancel_and_close_resolve_none() {
        let state = test_state();
        for method in ["cancel", "close"] {
            let (id, rx) = state.dialogs.open("confirm", None);
            let call = call_core(&state, &id, method, Value::Null).await.unwrap();
            assert_eq!(call, DialogCall::Resolved);
            assert_eq!(rx.await.unwrap(), None);
        }
    }

    #[tokio::test]
    async fn submit_validation_keeps_the_dialog_open() {
        let state = test_state();
        let methods: DialogMethods = Arc::new(|_id, method, params| {
            Box::pin(async move {
                match method.as_str() {
                    "submit" => {
                        if params["name"].as_str().unwrap_or_default().is_empty() {
                            return Err(invalid("name required"));
                        }
                        Ok(DialogStep::Resolve(json!({ "name": params["name"] })))
                    }
                    _ => Ok(DialogStep::KeepOpen),
                }
            })
        });
        let (id, rx) = state.dialogs.open("commit.shelve", Some(methods));
        assert!(call_core(&state, &id, "submit", json!({ "name": "" }))
            .await
            .is_err());
        assert!(state.dialogs.is_pending(&id));
        assert_eq!(
            call_core(&state, &id, "submit", json!({ "name": "wip" }))
                .await
                .unwrap(),
            DialogCall::Resolved
        );
        assert_eq!(rx.await.unwrap(), Some(json!({ "name": "wip" })));
    }

    #[tokio::test]
    async fn submit_operation_runs_before_resolving() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let state = test_state();
        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        let methods = submit_operation(move |payload: Value| {
            let flag = Arc::clone(&flag);
            async move {
                flag.store(true, Ordering::SeqCst);
                Ok(payload)
            }
        });
        let (id, rx) = state.dialogs.open("commit.shelve", Some(methods));
        let call = call_core(&state, &id, "submit", json!({ "name": "wip" }))
            .await
            .unwrap();
        assert_eq!(call, DialogCall::Resolved);
        // The operation ran *before* the dialog resolved.
        assert!(ran.load(Ordering::SeqCst));
        assert_eq!(rx.await.unwrap(), Some(json!({ "name": "wip" })));
    }

    #[tokio::test]
    async fn failing_submit_operation_keeps_the_dialog_open() {
        let state = test_state();
        let methods = submit_operation(|_payload: Value| async {
            Err::<Value, RpcError>(invalid("operation failed"))
        });
        let (id, rx) = state.dialogs.open("commit.rollback", Some(methods));
        let err = call_core(&state, &id, "submit", json!({ "keys": [] }))
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid");
        assert!(state.dialogs.is_pending(&id));
        // Cancelling afterwards still resolves the dialog.
        assert_eq!(
            call_core(&state, &id, "cancel", Value::Null).await.unwrap(),
            DialogCall::Resolved
        );
        assert_eq!(rx.await.unwrap(), None);
    }

    #[tokio::test]
    async fn sub_method_replies_through_the_scope() {
        let state = test_state();
        let methods: DialogMethods = Arc::new(|_id, method, _params| {
            Box::pin(async move {
                if method == "rows" {
                    Ok(DialogStep::Reply(json!({ "rows": [1, 2] })))
                } else {
                    Ok(DialogStep::KeepOpen)
                }
            })
        });
        let (id, _rx) = state.dialogs.open("commit.conflicts", Some(methods));
        let call = call_core(&state, &id, "rows", Value::Null).await.unwrap();
        assert_eq!(call, DialogCall::Value(json!({ "rows": [1, 2] })));
        assert!(state.dialogs.is_pending(&id));
    }

    #[tokio::test]
    async fn unknown_dialog_is_not_found() {
        let state = test_state();
        let err = call_core(&state, "dlg-missing", "submit", Value::Null)
            .await
            .unwrap_err();
        assert_eq!(err.code, "notFound");
    }

    #[tokio::test]
    async fn confirm_payload_has_the_dialog_shape() {
        let props = confirm_props(
            "Rollback",
            "Rollback 2 files?",
            &[("Rollback", true), ("Cancel", false)],
            Some("detail"),
        );
        assert_eq!(props["buttons"][0]["primary"], true);
        assert_eq!(props["buttons"][1]["label"], "Cancel");
        assert_eq!(props["details"], "detail");
        assert!(props["checkbox"].is_null());
    }

    #[test]
    fn dialog_host_is_reachable_through_the_state() {
        let state = test_state();
        let host: &DialogHost = &state.dialogs;
        assert_eq!(host.open_count(), 0);
    }
}

/// The typed Stage-2 dialog params must serialize to exactly the keys the
/// per-dialog method handlers read (`keys`, `yours`, `ref`,
/// `reinstateIndex`, ...).
#[cfg(test)]
mod typed_wire_tests {
    use super::*;

    #[test]
    fn dialog_params_use_the_frozen_wire_keys() {
        let accept = serde_json::to_value(&DialogConflictsAcceptParams {
            keys: vec!["/r\u{0}a.rs".into()],
            yours: true,
        })
        .unwrap();
        assert_eq!(accept, json!({ "keys": ["/r\u{0}a.rs"], "yours": true }));

        let drop = serde_json::to_value(&DialogStashDropParams {
            root: "/r".into(),
            ref_name: "stash@{0}".into(),
        })
        .unwrap();
        assert_eq!(drop, json!({ "root": "/r", "ref": "stash@{0}" }));
    }
}
