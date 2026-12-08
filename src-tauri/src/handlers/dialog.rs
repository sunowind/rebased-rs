//! `dialog:<dialogId>` scope: submit / cancel / interactive dialog methods,
//! plus the backend-driven Conflicts dialog used by `commit.resolveConflicts`,
//! `commit.mergeConflict` and the ops namespace.

use std::sync::Arc;

use rebased_types::merge::Side;
use rebased_core::conflicts::{
    ConflictKind, ConflictRow, ConflictSessionSnapshot, SideStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager, State};

use crate::dialog_host::{self, emit_typed_to, DialogMethods, DialogStep};
use crate::errors::{bool_field, invalid, not_found, str_field, str_list_field, unknown_method};
use crate::events;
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
            Some(handler) => match handler(dialog_id.to_string(), "submit".into(), params.clone()).await? {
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
            },
            // Static dialogs resolve with the submitted payload as-is.
            None => {
                host.resolve(dialog_id, Some(params));
                Ok(DialogCall::Resolved)
            }
        },
        other => match host.methods(dialog_id) {
            Some(handler) => match handler(dialog_id.to_string(), other.to_string(), params).await? {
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

/// Starts an iterative Conflicts session for `root` and opens the
/// `commit.conflicts` dialog in the background (fire-and-forget: the ops
/// call returns while the user resolves). Returns the dialog session id.
pub async fn start_conflicts_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
) -> Result<String, RpcError> {
    let (_, repo) = require_repo(state, Some(root.to_string()))?;
    let snapshot = state.conflicts.start_session(&repo, None).await?;
    let session_id = snapshot.session_id.clone();
    let payload = snapshot_payload(state, &snapshot);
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
        state.conflicts.end_session(&dialog_session);
        // The finished operation changes the workbench state.
        let _ = crate::handlers::commit::broadcast_state(&dialog_app, &state).await;
        crate::handlers::app::broadcast_repos(&dialog_app, &state);
        if let Ok(branches) = crate::handlers::branches::build_state(&state).await {
            if let Ok(value) = serde_json::to_value(&branches) {
                events::emit_event(&dialog_app, "branches", "state", value);
            }
        }
    });
    Ok(session_id)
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
            let scope = format!("dialog:{dialog_id}");
            let emit_rows = |payload: &Value| {
                events::emit_to_window(&app, MAIN_WINDOW, &scope, "rows", payload.clone());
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
                    let root = state
                        .conflicts
                        .session_snapshot(&session_id)
                        .await?
                        .root;
                    for path in paths(&params) {
                        // The window is linked to this dialog: every saved
                        // checkpoint refreshes its `rows` (resolved state and
                        // the `Accept and Finish` button).
                        windows::open_merge_window(
                            &app,
                            &state,
                            &session_id,
                            &root,
                            &path,
                            Some(&dialog_id),
                            false,
                        )?;
                    }
                    Ok(DialogStep::KeepOpen)
                }
                "accept" => {
                    let yours = bool_field(&params, "yours");
                    let side = if yours { Side::Left } else { Side::Right };
                    for path in paths(&params) {
                        state
                            .conflicts
                            .accept_side_quick(&session_id, &[path.as_str()], side)
                            .await?;
                    }
                    refresh_rows(&state, &session_id, &emit_rows).await?;
                    Ok(DialogStep::KeepOpen)
                }
                "revert" => {
                    for path in paths(&params) {
                        state
                            .conflicts
                            .revert_resolution(&session_id, &[path.as_str()])
                            .await?;
                    }
                    refresh_rows(&state, &session_id, &emit_rows).await?;
                    Ok(DialogStep::KeepOpen)
                }
                "resolveAutomatically" => {
                    state.conflicts.resolve_all_simple(&session_id).await?;
                    refresh_rows(&state, &session_id, &emit_rows).await?;
                    Ok(DialogStep::KeepOpen)
                }
                "acceptAndFinish" => {
                    state.conflicts.accept_and_finish(&session_id).await?;
                    Ok(DialogStep::ResolveCancel)
                }
                other => Err(unknown_method(&scope, other)),
            }
        })
    })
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
    let outcome = dialog_host::show_dialog(
        app,
        &state.dialogs,
        "log.newCommitMessage",
        props,
        None,
    )
    .await?;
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
pub struct DialogUnstashSubmitParams {
    pub root: String,
    #[serde(rename = "ref")]
    pub ref_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub pop: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub reinstate_index: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DialogCreatePatchBrowseFileParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DialogCreatePatchSubmitParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub keys: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub to_clipboard: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub base_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub reverse: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DialogRebaseCommitChangesParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    pub hashes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DialogRebaseShowDiffParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    pub change: rebased_types::Change,
    pub hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DialogRebaseSubmitParams {
    pub entries: Vec<rebased_types::RebaseTodoItem>,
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
pub async fn dialog_conflicts_rows(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
) -> Result<Value, RpcError> {
    call(&app, state.inner(), &dialog_id, "rows", &()).await
}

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

#[tauri::command]
#[specta::specta]
pub async fn dialog_unstash_submit(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    params: DialogUnstashSubmitParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), &dialog_id, "submit", &params)
        .await
        .map(|_| ())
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

#[tauri::command]
#[specta::specta]
pub async fn dialog_create_patch_submit(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    params: DialogCreatePatchSubmitParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), &dialog_id, "submit", &params)
        .await
        .map(|_| ())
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

#[tauri::command]
#[specta::specta]
pub async fn dialog_rebase_submit(
    app: AppHandle,
    state: State<'_, AppState>,
    dialog_id: String,
    params: DialogRebaseSubmitParams,
) -> Result<Value, RpcError> {
    call(&app, state.inner(), &dialog_id, "submit", &params).await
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

        let submit = serde_json::to_value(&DialogUnstashSubmitParams {
            root: "/r".into(),
            ref_name: "stash@{0}".into(),
            branch: None,
            pop: Some(true),
            reinstate_index: Some(true),
        })
        .unwrap();
        assert_eq!(
            submit,
            json!({
                "root": "/r",
                "ref": "stash@{0}",
                "pop": true,
                "reinstateIndex": true,
            })
        );
    }
}
