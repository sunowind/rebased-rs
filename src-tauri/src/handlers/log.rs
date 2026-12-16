//! `log` namespace + `log:<tabId>` instance scope (Git Log multi-tab engine).
//!
//! - `log.openTab` creates a tab through [`LogService::open_tab`] and returns
//!   its `LogInit`; `log.closeTab` disposes it.
//! - `log:<tabId>` forwards the complete instance method table to
//!   [`LogService::dispatch`] (rows / details / context / containingBranches /
//!   signatures / cherryPicked / myBranches / authors / findCommit /
//!   setFilters / setOptions / setSettings / refresh / fileDiff) and adds the
//!   host-side methods `openDiff` / `openBlame` / `pickPaths` / `action`.
//! - Backend events are forwarded by [`forward_event`] with the frozen
//!   `{ scope, name, data }` envelope (docs/CONTRACTS.md §2.4).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use rebased_core::log::filters::empty_filters;
use rebased_core::log::model::default_options;
use rebased_core::log::service::{LogTabEvent, OpenTabRequest};
use rebased_core::ops::engine::{self, OperationOutcome, RunOptions};
use rebased_core::ops::history;
use rebased_core::ops::rebase_editor::{RebaseEntry, RebasePin, RebaseWorktreePin};
use rebased_core::repo::relative_to_root;
use rebased_types::ops::RebaseTodoItem;
use rebased_types::{Change, LogCompare, LogFilters, LogMode, LogOptions};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager, State};

use crate::dialog_host::{emit_typed_to, show_dialog, DialogMethods, DialogStep};
use crate::errors::{
    invalid, not_found, parse_params, str_field, str_list_field, to_json, unknown_method,
};
use crate::events;
use crate::handlers::dialog;
use crate::handlers::ops::outcome_json;
use crate::handlers::{
    args_root, normalize_revision, open_external_path, open_http_url, require_open_repo,
    require_root, validate_repo_relative_path, write_clipboard,
};
use crate::rpc::RpcError;
use crate::windows::{self, DiffWindowRequest, MAIN_WINDOW};
use crate::AppState;

mod apply_commits;
mod checkout;
mod compound;
pub(super) mod history_preview;
mod integrate_ref;
mod local_ref;
pub(super) mod new_branch;
#[cfg(test)]
mod parent_preview_tests;
mod rebase_preview;
mod remove_commits;
mod repository_revision;
mod restore_files;
mod selected_changes;
mod tags;
mod update_ref;
pub(crate) use checkout::Target as LogResetTarget;

// ---------------------------------------------------------------- namespace

/// Dispatches the namespace-level `log.*` methods.
pub async fn dispatch_namespace(
    _app: &AppHandle,
    state: &AppState,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    match method {
        "openTab" => open_tab(state, params.unwrap_or(Value::Null)).await,
        "closeTab" => {
            let p: TabIdParams = parse_params(params, "log.closeTab")?;
            state.log.close_tab(&p.tab_id).await;
            Ok(Value::Null)
        }
        other => Err(unknown_method("log", other)),
    }
}

/// `log.openTab` — creates the tab and loads its first page.
pub async fn open_tab(state: &AppState, params: Value) -> Result<Value, RpcError> {
    let request = open_tab_request(state, &params)?;
    let init = state.log.open_tab(request).await?;
    to_json(&init)
}

fn open_tab_request(state: &AppState, params: &Value) -> Result<OpenTabRequest, RpcError> {
    let mut roots = str_list_field(params, "repoRoots");
    if roots.is_empty() {
        if let Some(root) = str_field(params, "repoRoot") {
            roots = vec![root];
        }
    }
    if roots.is_empty() {
        roots = state.active_root().into_iter().collect();
    }
    if roots.is_empty() {
        return Err(not_found("log.openTab: no repository is open"));
    }
    let mode = match str_field(params, "mode").as_deref() {
        Some("history") | Some("fileHistory") => LogMode::History,
        Some("compare") | Some("compareRefs") => LogMode::Compare,
        _ => LogMode::Log,
    };
    let mut filters: LogFilters = match params.get("filters") {
        Some(value) if !value.is_null() => serde_json::from_value(value.clone())
            .map_err(|e| invalid(format!("invalid log filters: {e}")))?,
        _ => empty_filters(),
    };
    let path_list = str_list_field(params, "paths");
    if !path_list.is_empty() && filters.paths.is_empty() {
        filters.paths = path_list;
    }
    let options: LogOptions = match params.get("options") {
        Some(value) if !value.is_null() => serde_json::from_value(value.clone())
            .map_err(|e| invalid(format!("invalid log options: {e}")))?,
        _ => default_options(),
    };
    let refs = str_list_field(params, "refs");
    let compare: Option<LogCompare> = match params.get("compare") {
        Some(value) if !value.is_null() => Some(
            serde_json::from_value(value.clone())
                .map_err(|e| invalid(format!("invalid log compare: {e}")))?,
        ),
        _ => match refs.as_slice() {
            [left, right, ..] => Some(LogCompare {
                ref_name: left.clone(),
                with: right.clone(),
            }),
            _ => None,
        },
    };
    let multi = params
        .get("multi")
        .and_then(Value::as_bool)
        .unwrap_or(roots.len() > 1);
    Ok(OpenTabRequest {
        mode,
        repo_roots: roots,
        multi,
        filters,
        options,
        compare,
        select: str_field(params, "select"),
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TabIdParams {
    tab_id: String,
}

// ---------------------------------------------------------------- instance

/// Dispatches `log:<tabId>`: host methods first, then the engine's table.
pub async fn dispatch_tab(
    app: &AppHandle,
    state: &AppState,
    tab_id: &str,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    let params = params.unwrap_or(Value::Null);
    match method {
        "openDiff" => {
            let root = require_root(state, str_field(&params, "root"))?;
            let path = str_field(&params, "path")
                .ok_or_else(|| invalid("log.openDiff requires a path"))?;
            let before = normalize_revision(&str_field(&params, "left").unwrap_or_default());
            let after = normalize_revision(&str_field(&params, "right").unwrap_or_default());
            let mut request = DiffWindowRequest::diff(&root, &path, &before, &after);
            request.old_path = str_field(&params, "oldPath");
            windows::open_diff_window(app, &request)?;
            Ok(Value::Null)
        }
        "openBlame" => {
            let root = require_root(state, str_field(&params, "root"))?;
            let path = str_field(&params, "path")
                .ok_or_else(|| invalid("log.openBlame requires a path"))?;
            let revision = str_field(&params, "revision");
            let request = DiffWindowRequest::blame(&root, &path, revision.as_deref());
            windows::open_diff_window(app, &request)?;
            Ok(Value::Null)
        }
        "pickPaths" => pick_paths(app, state, &params).await,
        // docs/CONTRACTS.md §7 / shell "link commit into the log": selects an
        // already loaded commit; `selected: false` means "not loaded yet".
        "selectRow" => {
            let hash = str_field(&params, "hash")
                .ok_or_else(|| invalid("log.selectRow requires a hash"))?;
            let tab = state
                .log
                .tab(tab_id)
                .ok_or_else(|| not_found(format!("no log tab: {tab_id}")))?;
            let selected = tab.select(&hash).await?;
            Ok(json!({ "selected": selected }))
        }
        "action" => action(app, state, tab_id, params).await,
        other => tab_call(state, tab_id, other, params).await,
    }
}

/// The engine's instance method table (`LogService::dispatch`).
pub async fn tab_call(
    state: &AppState,
    tab_id: &str,
    method: &str,
    params: Value,
) -> Result<Value, RpcError> {
    if state.log.tab(tab_id).is_none() {
        return Err(not_found(format!("no log tab: {tab_id}")));
    }
    let params = if params.is_null() { json!({}) } else { params };
    state
        .log
        .dispatch(tab_id, method, params)
        .await
        .map_err(Into::into)
}

/// `pickPaths`: native file or folder picker, starting at the log repository.
async fn pick_paths(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let root = require_root(state, str_field(params, "root"))?;
    let directories = params
        .get("directories")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let start = root.clone();
    let dialog_app = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        let picker = dialog_app.dialog().file().set_directory(start);
        if directories {
            picker.blocking_pick_folders()
        } else {
            picker.blocking_pick_files()
        }
    })
    .await
    .map_err(|e| RpcError::new("unknown", format!("file picker task failed: {e}")))?;
    let Some(files) = picked else {
        return Ok(Value::Null);
    };
    let mut out: Vec<String> = Vec::new();
    for file in files {
        let path = file
            .into_path()
            .map_err(|e| invalid(format!("selected file is not accessible: {e}")))?;
        let rel = relative_to_root(Path::new(&root), &path)
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        out.push(rel);
    }
    Ok(json!(out))
}

// ---------------------------------------------------------------- events

/// Typed Stage-2 log-tab events. Each carries `tabId` so the frontend can
/// route it to the owning tab; the payload fields mirror the frozen
/// `log:<tabId>` scope data exactly.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct LogRefreshEvent {
    pub tab_id: String,
    pub event: rebased_types::RefreshEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct LogSelectCommitEvent {
    pub tab_id: String,
    pub hash: String,
    pub index: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct LogSettingsEvent {
    pub tab_id: String,
    pub settings: rebased_types::LogUiSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct LogLoadingEvent {
    pub tab_id: String,
    pub loading: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct LogSignatureEvent {
    pub tab_id: String,
    pub signatures: HashMap<String, rebased_types::SignatureInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct LogOptionsChangedEvent {
    pub tab_id: String,
    pub options: LogOptions,
    pub total: u32,
    pub done: bool,
    pub gen: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct LogFiltersResetEvent {
    pub tab_id: String,
    pub filters: LogFilters,
}

/// Forwards one [`LogTabEvent`] via typed `tauri-specta` events (to the main window).
pub fn forward_event(app: &AppHandle, event: LogTabEvent) {
    match event {
        LogTabEvent::Console(line) => {
            let _ = tauri::Emitter::emit(
                app,
                <crate::handlers::app::AppConsoleEvent as tauri_specta::Event>::NAME,
                &crate::handlers::app::AppConsoleEvent { line },
            );
        }
        LogTabEvent::Refresh { tab_id, event } => {
            emit_typed_to(app, MAIN_WINDOW, &LogRefreshEvent { tab_id, event });
        }
        LogTabEvent::SelectCommit {
            tab_id,
            hash,
            index,
            total,
        } => {
            emit_typed_to(
                app,
                MAIN_WINDOW,
                &LogSelectCommitEvent {
                    tab_id,
                    hash,
                    index,
                    total,
                },
            );
        }
        LogTabEvent::Settings { tab_id, settings } => {
            emit_typed_to(app, MAIN_WINDOW, &LogSettingsEvent { tab_id, settings });
        }
        LogTabEvent::Loading { tab_id, loading } => {
            emit_typed_to(app, MAIN_WINDOW, &LogLoadingEvent { tab_id, loading });
        }
        LogTabEvent::Signature { tab_id, signatures } => {
            emit_typed_to(app, MAIN_WINDOW, &LogSignatureEvent { tab_id, signatures });
        }
        LogTabEvent::OptionsChanged {
            tab_id,
            options,
            total,
            done,
            gen,
        } => {
            emit_typed_to(
                app,
                MAIN_WINDOW,
                &LogOptionsChangedEvent {
                    tab_id,
                    options,
                    total,
                    done,
                    gen,
                },
            );
        }
        LogTabEvent::FiltersReset { tab_id, filters } => {
            emit_typed_to(app, MAIN_WINDOW, &LogFiltersResetEvent { tab_id, filters });
        }
    }
}

// ---------------------------------------------------------------- actions

/// `log:<tabId>` / `action { command, args }` — the host half of the log
/// context menus (p1-log-web-summary.md §2.3). Every command maps onto the
/// `commit` / `ops` / window / clipboard primitives.
pub async fn action(
    app: &AppHandle,
    state: &AppState,
    tab_id: &str,
    params: Value,
) -> Result<Value, RpcError> {
    let command =
        str_field(&params, "command").ok_or_else(|| invalid("log.action requires a command"))?;
    let args = params.get("args").cloned().unwrap_or(Value::Null);
    match command.as_str() {
        "copy" => {
            let text = str_field(&args, "text")
                .or_else(|| {
                    let hashes = str_list_field(&args, "hashes");
                    (!hashes.is_empty()).then(|| hashes.join("\n"))
                })
                .unwrap_or_default();
            write_clipboard(app, &text)?;
            Ok(Value::Null)
        }
        "openUrl" => {
            let url = str_field(&args, "url")
                .ok_or_else(|| invalid("log.action openUrl requires a url"))?;
            // http(s) only: `file://`, `javascript:` and option-like targets
            // never reach the platform opener.
            open_http_url(&url)?;
            Ok(Value::Null)
        }
        "commit" => commit_action(app, state, tab_id, &args).await,
        "change" => change_action(app, state, tab_id, &args).await,
        "branch" => branch_action(app, state, &args, Some(tab_id)).await,
        "command" => host_command(app, state, tab_id, &args).await,
        other => Err(invalid(format!("log.action: unknown command {other:?}"))),
    }
}

async fn commit_action(
    app: &AppHandle,
    state: &AppState,
    tab_id: &str,
    args: &Value,
) -> Result<Value, RpcError> {
    let id = str_field(args, "id").ok_or_else(|| invalid("log.action commit requires id"))?;
    if id == "addToRemote" {
        return Err(crate::errors::unsupported(
            "Adding selected commits to a different remote branch is not available",
        ));
    }
    if id == "pushUpTo" {
        return open_push_up_to_dialog(app, state, args).await;
    }
    if id == "newTag" {
        return tags::open(app, state, tab_id, args).await;
    }
    if id == "historyGet" {
        return history_get(state, tab_id, args).await;
    }
    if matches!(
        id.as_str(),
        "historyShowFile" | "historyCompareWithLocal" | "historyDiff"
    ) {
        let request = history_preview::request(state, tab_id, args, &id).await?;
        windows::open_diff_window(app, &request)?;
        return Ok(Value::Null);
    }
    if id == "historyAnnotate" {
        let request = history_annotation_request(state, tab_id, args).await?;
        windows::open_diff_window(app, &request)?;
        return Ok(Value::Null);
    }
    if id == "createPatch" {
        let tab = state
            .log
            .tab(tab_id)
            .ok_or_else(|| not_found(format!("no log tab: {tab_id}")))?;
        let patch = if tab.is_file_history().await {
            file_history_patch(state, &tab, args).await?
        } else {
            commit_log_patch(state, args).await?
        };
        write_clipboard(app, &patch)?;
        return Ok(Value::Null);
    }
    if matches!(id.as_str(), "fixup" | "squashInto") {
        let plan = plan_staged_rewrite(state, tab_id, args).await?;
        let response = show_dialog(
            app,
            &state.dialogs,
            "confirm",
            staged_rewrite_props(&plan),
            None,
        )
        .await?;
        let Some(outcome) =
            finish_staged_rewrite(state, tab_id, args, &plan, response.as_ref()).await?
        else {
            return Ok(Value::Null);
        };
        dialog::open_conflicts_if_any(app, state, &plan.root).await?;
        if !outcome.is_success() {
            return Err(invalid(format!("Rewrite did not complete. Inspect HEAD, the index and rebase state before continuing: {}", outcome.output())));
        }
        return Ok(outcome_json(&outcome));
    }
    if id == "interactiveRebase" {
        let plan = plan_interactive_rebase_from_log(state, args).await?;
        return show_interactive_rebase_dialog(app, state, plan)
            .await
            .map(|()| Value::Null);
    }
    if matches!(
        id.as_str(),
        "compareVersions" | "compareWithLocal" | "showDiff"
    ) {
        let request = log_comparison_request(state, &id, args).await?;
        windows::open_diff_window(app, &request)?;
        return Ok(Value::Null);
    }
    if matches!(id.as_str(), "newBranch" | "reset") {
        let target = checkout::Target::capture(state, tab_id, args).await?;
        target.open_dialog(app, state, tab_id, &id).await?;
        return Ok(Value::Null);
    }
    if matches!(id.as_str(), "undo" | "drop" | "squash") {
        return remove_commits::open(app, state, tab_id, args, &id).await;
    }
    if matches!(id.as_str(), "cherryPick" | "revert") {
        return apply_commits::open(app, state, tab_id, args, &id).await;
    }
    if matches!(id.as_str(), "checkoutBranch" | "checkoutRevision") {
        return checkout::run(app, state, tab_id, args).await;
    }
    if id == "showRepositoryAtRevision" {
        let request = repository_revision::request(state, tab_id, args).await?;
        windows::open_diff_window(app, &request)?;
        return Ok(Value::Null);
    }
    let root = args_root(state, args)?;
    let root = require_open_repo(state, &root)?;
    let hashes = str_list_field(args, "hashes");
    let exec = &state.executor;
    match id.as_str() {
        "copy" => {
            let text = str_field(args, "arg").unwrap_or_else(|| hashes.join("\n"));
            write_clipboard(app, &text)?;
            Ok(Value::Null)
        }
        "showInLog" => {
            let hash = hashes
                .first()
                .cloned()
                .ok_or_else(|| invalid("showInLog requires a hash"))?;
            let _ = tab_id;
            show_in_log(state, &root, &hash).await
        }
        "reword" => {
            let hash = hashes
                .first()
                .cloned()
                .ok_or_else(|| invalid("log.action reword requires a hash"))?;
            let message = match str_field(args, "message").or_else(|| str_field(args, "arg")) {
                Some(message) => message,
                None => {
                    let original = history::commit_messages(exec, Path::new(&root), &hashes)
                        .await?
                        .first()
                        .map(|c| c.body.clone())
                        .unwrap_or_default();
                    match dialog::input_message(
                        app,
                        state,
                        &format!("Edit commit message of {}", &hash[..hash.len().min(8)]),
                        &original,
                        "Reword",
                    )
                    .await?
                    {
                        Some(message) => message,
                        None => return Ok(Value::Null),
                    }
                }
            };
            let outcome = history::reword_commit(
                exec,
                Path::new(&root),
                &hash,
                &message,
                &history::InteractiveRebaseOptions::default(),
            )
            .await?;
            dialog::open_conflicts_if_any(app, state, &root).await?;
            Ok(outcome_json(&outcome))
        }
        "compareVersionsFiles" => {
            let revision = hashes.first().cloned().unwrap_or_else(|| "HEAD".into());
            let path = resolve_action_path(state, &root, args, &hashes).await?;
            windows::open_diff_window(
                app,
                &DiffWindowRequest::blame(&root, &path, Some(&revision)),
            )?;
            Ok(Value::Null)
        }
        other => Err(invalid(format!("log.action commit: unknown id {other:?}"))),
    }
}

/// Build the entire selection before writing once. A multi-root Log may have
/// several identical relative paths, none belonging to the active repository.
async fn changed_paths_text(
    state: &AppState,
    tab_id: &str,
    changes: &[Change],
    absolute: bool,
) -> Result<String, RpcError> {
    if changes.is_empty() {
        return Err(invalid("copy path requires a selected change"));
    }
    let tab = state
        .log
        .tab(tab_id)
        .ok_or_else(|| not_found(format!("no log tab: {tab_id}")))?;
    let mut checked = std::collections::HashSet::new();
    let mut lines = Vec::with_capacity(changes.len());
    for change in changes {
        let root = &change.root;
        if checked.insert(root) {
            let repo = state
                .repos
                .get(root)
                .ok_or_else(|| not_found(format!("repository is not open: {root}")))?;
            if repo.root().to_str() != Some(root.as_str())
                || root.chars().any(char::is_control)
                || !tab.contains_repository(&repo).await
            {
                return Err(invalid(
                    "copy path requires an exact repository in this log tab",
                ));
            }
        }
        let path = validate_repo_relative_path(root, &change.path)?;
        lines.push(if absolute {
            path.to_string_lossy().into_owned()
        } else {
            change.path.clone()
        });
    }
    Ok(lines.join("\n"))
}

async fn change_action(
    app: &AppHandle,
    state: &AppState,
    tab_id: &str,
    args: &Value,
) -> Result<Value, RpcError> {
    let id = str_field(args, "id").ok_or_else(|| invalid("log.action change requires id"))?;
    let changes: Vec<Change> = args
        .get("changes")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| invalid(format!("invalid changes payload: {e}")))?
        .unwrap_or_default();
    if matches!(id.as_str(), "dropSelected" | "extractSelected") {
        return selected_changes::open(app, state, tab_id, args, changes).await;
    }
    // Snapshot restoration has no active-repository or arbitrary revision fallback.
    if matches!(id.as_str(), "revertSelected" | "applySelected") {
        return restore_files::open(app, state, tab_id, args, &changes, &id).await;
    }
    if matches!(id.as_str(), "copyPath" | "copyAbsolutePath") {
        let absolute =
            id == "copyAbsolutePath" || str_field(args, "arg").as_deref() == Some("absolute");
        let text = changed_paths_text(state, tab_id, &changes, absolute).await?;
        write_clipboard(app, &text)?;
        return Ok(Value::Null);
    }
    if id == "createPatch" {
        let patch = changed_files_patch(state, args, &changes).await?;
        write_clipboard(app, &patch)?;
        return Ok(Value::Null);
    }
    if id == "compareBeforeWithLocal" {
        let request = compare_before_local_request(state, args, &changes).await?;
        windows::open_diff_window(app, &request)?;
        return Ok(Value::Null);
    }
    if matches!(
        id.as_str(),
        "compareWithLocal" | "openRepositoryVersion" | "get"
    ) {
        let request = changed_file_request(state, args, &changes).await?;
        windows::open_diff_window(app, &request)?;
        return Ok(Value::Null);
    }
    let root = args_root(state, args)?;
    let root = require_open_repo(state, &root)?;
    // Every selected change must belong to an opened repository and stay
    // inside it (multi-repository log tabs carry one root per change).
    for change in &changes {
        let change_root = if change.root.trim().is_empty() {
            root.clone()
        } else {
            change.root.clone()
        };
        let change_root = require_open_repo(state, &change_root)?;
        validate_repo_relative_path(&change_root, &change.path)?;
    }
    let first = changes.first();
    match id.as_str() {
        "diff" => {
            let change = first.ok_or_else(|| invalid("log.action diff requires a change"))?;
            let before =
                normalize_revision(&str_field(args, "left").unwrap_or_else(|| "HEAD".into()));
            let after =
                normalize_revision(&str_field(args, "right").unwrap_or_else(|| "WORKTREE".into()));
            let mut request = DiffWindowRequest::diff(&root, &change.path, &before, &after);
            request.old_path = change.old_path.clone();
            windows::open_diff_window(app, &request)?;
            Ok(Value::Null)
        }
        "editSource" => {
            for change in &changes {
                open_external_path(&root, &change.path)?;
            }
            Ok(Value::Null)
        }
        "followDiff" => Ok(Value::Null),
        other => Err(invalid(format!("log.action change: unknown id {other:?}"))),
    }
}

pub(crate) async fn branch_action(
    app: &AppHandle,
    state: &AppState,
    args: &Value,
    tab_id: Option<&str>,
) -> Result<Value, RpcError> {
    let id = str_field(args, "id").ok_or_else(|| invalid("log.action branch requires id"))?;
    if command_id(&id) == "update" {
        return update_ref::run(app, state, args, tab_id).await;
    }
    if command_id(&id) == "newBranchFrom" {
        return new_branch::open(app, state, args, tab_id).await;
    }
    if command_id(&id) == "deleteLocals" {
        return local_ref::delete_locals(app, state, args, tab_id).await;
    }
    if command_id(&id) == "toggleFavorite" {
        crate::handlers::branches::favorite(state, args, tab_id).await?;
        return Ok(Value::Null);
    }
    let name =
        str_field(args, "name").ok_or_else(|| invalid("log.action branch requires a name"))?;
    let kind = ref_kind_of(args);
    let action_id = command_id(&id);
    if action_id == "push" && kind == rebased_types::BranchRefKind::Tag {
        let review = TagPush::read(state, args, tab_id).await?;
        let answer = show_dialog(app, &state.dialogs, "confirm", review.props(), None).await?;
        if review.finish(state, answer.as_ref()).await? {
            crate::handlers::ops::after_dialog_operation(app, state, &review.pin.root).await;
            events::emit_info_toast(
                app,
                "Push Tag",
                format!("Pushed {} to {}.", review.reference, review.remote),
            );
            return Ok(json!({ "ok": true }));
        }
        return Ok(Value::Null);
    }
    if matches!(action_id, "checkoutAndRebase" | "checkoutAndUpdate") {
        return compound::run(app, state, args, tab_id).await;
    }
    if matches!(
        action_id,
        "mergeIntoCurrent" | "rebaseCurrentOnto" | "pullMerge" | "pullRebase"
    ) {
        return integrate_ref::run(app, state, args, tab_id).await;
    }
    if action_id == "checkout" {
        let root = str_field(args, "root").ok_or_else(|| invalid("Missing checkout repository"))?;
        let result = checkout::run_ref(state, args, tab_id).await?;
        crate::handlers::ops::after_dialog_operation(app, state, &root).await;
        return Ok(result);
    }
    if action_id == "rename"
        || (action_id == "delete" && kind == rebased_types::BranchRefKind::Local)
    {
        return local_ref::run(app, state, args, tab_id, action_id == "delete").await;
    }
    if action_id == "delete" && kind == rebased_types::branches::BranchRefKind::Remote {
        return super::remote_branch_delete::open(app, state, args).await;
    }
    if action_id == "delete" && kind == rebased_types::BranchRefKind::Tag {
        return tags::delete(app, state, args, tab_id).await;
    }
    if action_id == "compare" {
        if let Some(request) = ref_current_comparison(state, args).await? {
            windows::open_diff_window(app, &request)?;
        } else {
            events::emit_info_toast(app, "Compare with Current", "No file differences.".into());
        }
        return Ok(Value::Null);
    }
    let root = if action_id == "trackRemote" {
        tracked_branch_root(args)?
    } else if action_id == "showDiffWithWorkingTree" {
        str_field(args, "root")
            .ok_or_else(|| invalid("Ref comparison requires an explicit repository"))?
    } else {
        args_root(state, args)?
    };
    let root = require_open_repo(state, &root)?;
    // Ref submenu actions that are not plain branch commands. The prefix is
    // kept: a bare `open` / `create` would be indistinguishable from branch
    // commands, so both spellings are routed explicitly here.
    if let Some(open) = crate::handlers::branches::worktree_command(&id) {
        return worktree_action(app, state, &root, &name, args, open).await;
    }
    match action_id {
        "trackRemote" => open_tracked_branch_dialog(app, state, args, tab_id).await,
        "showDiffWithWorkingTree" => {
            if let Some(request) = ref_worktree_request(
                state,
                &root,
                &name,
                kind,
                str_field(args, "path").as_deref(),
            )
            .await?
            {
                windows::open_diff_window(app, &request)?;
            }
            Ok(Value::Null)
        }
        "push" => {
            let raw_roots = str_list_field(args, "roots");
            let target_roots: Vec<String> = if raw_roots.is_empty() {
                vec![root.clone()]
            } else {
                let mut validated = Vec::with_capacity(raw_roots.len());
                for item in raw_roots {
                    validated.push(require_open_repo(state, &item)?);
                }
                validated
            };
            if kind != rebased_types::branches::BranchRefKind::Local {
                return Err(invalid("Only local branches or tags can be pushed"));
            }
            crate::handlers::ops::open_push_dialog_for_branch(app, state, &target_roots, &name)
                .await?;
            Ok(Value::Null)
        }
        other => Err(invalid(format!("log.action branch: unknown id {other:?}"))),
    }
}

/// Keep both the displayed commit and the actual tag object: replacing the
/// annotation can leave a commit unchanged. Never expose effective URLs.
pub(super) struct TagPush {
    pin: checkout::Target,
    tab: Option<String>,
    reference: String,
    object: String,
    remote: String,
    url: Vec<u8>,
}

impl TagPush {
    pub(super) async fn read(
        state: &AppState,
        args: &Value,
        tab: Option<&str>,
    ) -> Result<Self, RpcError> {
        if args["type"] != "tag" {
            return Err(invalid("Select one tag to push."));
        }
        let (pin, reference) = checkout::capture_ref(state, args, tab).await?;
        if args["root"] != pin.root || args["name"] != &reference["refs/tags/".len()..] {
            return Err(invalid("Select one tag to push."));
        }
        let path = Path::new(&pin.root);
        let remotes = rebased_core::ops::remote::list_remotes(&state.executor, path).await?;
        let remote = rebased_core::ops::remote::default_remote(&remotes)
            .ok_or_else(|| invalid("The repository has no remote"))?;
        validate_revision_arg(&remote)?;
        if remote == "." {
            return Err(invalid("Select a configured remote before pushing."));
        }
        let url = crate::handlers::ops::push_url(state, &pin.root, &remote, false).await?;
        let object = Self::tag_object(state, &pin, &reference).await?;
        Ok(Self {
            pin,
            tab: tab.map(str::to_owned),
            reference,
            object,
            remote,
            url,
        })
    }

    async fn tag_object(
        state: &AppState,
        pin: &checkout::Target,
        reference: &str,
    ) -> Result<String, RpcError> {
        let stale = || invalid("The selected tag changed. Refresh and review it again.");
        let repo = Some(Path::new(&pin.root));
        let exec = &state.executor;
        exec.run(repo, &["check-ref-format", reference]).await?;
        let info = exec.run(repo, &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(*objectname)%00%(*objecttype)%00%(symref)",
            "--", reference,
        ]).await?;
        let raw = std::str::from_utf8(&info.stdout).map_err(|_| stale())?;
        let fields: Vec<_> = raw.trim_end_matches('\n').split('\0').collect();
        match fields.as_slice() {
            [name, oid, "commit", "", "", ""] if *name == reference && *oid == pin.hash => {
                Ok((*oid).into())
            }
            [name, oid, "tag", peeled, "commit", ""]
                if *name == reference && *peeled == pin.hash =>
            {
                Ok((*oid).into())
            }
            _ => Err(stale()),
        }
    }

    pub(super) fn props(&self) -> Value {
        let details = format!(
            "Repository: {}\nDestination: {} → {}\nTag object: {}\nCommit: {}",
            self.pin.root, self.remote, self.reference, self.object, self.pin.hash,
        );
        dialog::confirm_props(
            "Push Tag",
            "Push only this tag to the configured remote?",
            &[("Cancel", true), ("Push", false)],
            Some(&details),
        )
    }

    pub(super) async fn finish(
        &self,
        state: &AppState,
        answer: Option<&Value>,
    ) -> Result<bool, RpcError> {
        if answer.and_then(dialog::chosen_button).as_deref() != Some("Push") {
            return Ok(false);
        }
        self.pin.verify_ref(state, self.tab.as_deref()).await?;
        if Self::tag_object(state, &self.pin, &self.reference).await? != self.object
            || crate::handlers::ops::push_url(state, &self.pin.root, &self.remote, false).await?
                != self.url
        {
            return Err(invalid(
                "The tag or push destination changed. Review Push Tag again.",
            ));
        }
        push_one_ref(
            &state.executor,
            Path::new(&self.pin.root),
            &self.remote,
            &self.object,
            &self.reference,
        )
        .await
    }
}

/// A single historical push. Do not use a branch ref as the source or infer a default remote.
#[derive(PartialEq, Eq)]
struct PushUpToPlan {
    branch: String,
    source: String,
    remote: String,
    target: String,
    push_url: String,
}

fn push_up_to_request(args: &Value) -> Result<(String, String, String), RpcError> {
    let root = str_field(args, "root")
        .filter(|root| !root.trim().is_empty())
        .ok_or_else(|| invalid("Select a commit in one repository to push"))?;
    let branch = str_field(args, "branch")
        .filter(|branch| !branch.trim().is_empty())
        .ok_or_else(|| invalid("Select a commit on the current local branch to push"))?;
    let hashes = str_list_field(args, "hashes");
    let [source] = hashes.as_slice() else {
        return Err(invalid("Select exactly one commit to push"));
    };
    if !matches!(source.len(), 40 | 64) || !source.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("A full commit ID is required"));
    }
    Ok((root, branch, source.clone()))
}

async fn unique_push_setting(
    exec: &rebased_core::exec::GitExecutor,
    root: &Path,
    key: &str,
) -> Result<String, RpcError> {
    let out = exec
        .run_with(
            Some(root),
            &["config", "--null", "--get-all", key],
            rebased_core::exec::ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    // Strip just the last delimiter so an empty duplicate setting cannot be ignored.
    let stdout = out.stdout_utf8();
    if out.exit_code == 0 {
        if let Some(value) = stdout.strip_suffix('\0') {
            if !value.trim().is_empty() && !value.contains('\0') {
                return Ok(value.to_string());
            }
        }
    }
    Err(invalid(
        "The current branch needs one configured remote upstream",
    ))
}

async fn plan_push_up_to(
    exec: &rebased_core::exec::GitExecutor,
    root: &Path,
    branch: &str,
    source: &str,
) -> Result<PushUpToPlan, RpcError> {
    // Symbolic ref without --short avoids ambiguity when a tag has the same name.
    let current = exec
        .run_with(
            Some(root),
            &["symbolic-ref", "--quiet", "HEAD"],
            rebased_core::exec::ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    if current.exit_code != 0 || current.stdout_utf8().trim() != format!("refs/heads/{branch}") {
        return Err(invalid(
            "The current branch changed. Reopen the Log menu to review the push.",
        ));
    }
    let source = engine::rev_parse(exec, root, source)
        .await
        .filter(|resolved| resolved.eq_ignore_ascii_case(source))
        .ok_or_else(|| invalid("The selected commit is no longer available"))?;
    if !engine::is_ancestor(exec, root, &source, "HEAD").await {
        return Err(invalid("The selected commit is not on the current branch"));
    }
    if engine::detect_operation(exec, root).await != rebased_types::OngoingOperation::None {
        return Err(invalid("Finish the current Git operation before pushing"));
    }
    let remote = unique_push_setting(exec, root, &format!("branch.{branch}.remote")).await?;
    if remote == "." || validate_revision_arg(&remote).is_err() {
        return Err(invalid(
            "The current branch needs one configured remote upstream",
        ));
    }
    let target = unique_push_setting(exec, root, &format!("branch.{branch}.merge")).await?;
    if !target.starts_with("refs/heads/") || validate_revision_arg(&target).is_err() {
        return Err(invalid("The configured upstream must be a remote branch"));
    }
    exec.run(Some(root), &["check-ref-format", &target]).await?;
    let urls = exec
        .run_with(
            Some(root),
            &["remote", "get-url", "--push", "--all", "--", &remote],
            rebased_core::exec::ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    let stdout = urls.stdout_utf8();
    let mut lines = stdout.lines();
    let push_url = lines
        .next()
        .filter(|url| !url.trim().is_empty() && !url.chars().any(char::is_control));
    let push_url = push_url
        .filter(|_| urls.exit_code == 0 && lines.next().is_none())
        .ok_or_else(|| invalid("The configured upstream remote must have exactly one push URL"))?;
    Ok(PushUpToPlan {
        branch: branch.into(),
        source,
        remote,
        target,
        push_url: push_url.into(),
    })
}

async fn finish_push_up_to(
    exec: &rebased_core::exec::GitExecutor,
    root: &Path,
    plan: &PushUpToPlan,
    confirmation: Option<&Value>,
) -> Result<bool, RpcError> {
    if confirmation.and_then(dialog::chosen_button).as_deref() != Some("Push") {
        return Ok(false);
    }
    let current = plan_push_up_to(exec, root, &plan.branch, &plan.source).await?;
    if &current != plan {
        return Err(invalid(
            "The push destination changed. Reopen the Log menu to review it.",
        ));
    }
    push_one_ref(exec, root, &plan.remote, &plan.source, &plan.target).await
}

async fn push_one_ref(
    exec: &rebased_core::exec::GitExecutor,
    root: &Path,
    remote: &str,
    source: &str,
    target: &str,
) -> Result<bool, RpcError> {
    let refspec = format!("{}:{}", source, target);
    let mirror = format!("remote.{}.mirror=false", remote);
    let result = exec
        .run_with(
            Some(root),
            &[
                "-c",
                &mirror,
                "-c",
                "push.pushOption=",
                "push",
                "--porcelain",
                "--no-follow-tags",
                "--recurse-submodules=no",
                "--",
                remote,
                &refspec,
            ],
            rebased_core::exec::ExecOptions {
                // An effective remote push URL can include credentials: never echo command output.
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    if result.exit_code != 0 {
        let outcome = result.stdout_utf8();
        let message = if outcome.contains("non-fast-forward") || outcome.contains("fetch first") {
            format!(
                "Push rejected by {}/{}. No merge, rebase or force-push was attempted.",
                remote, target
            )
        } else {
            format!(
                "Push to {}/{} failed. No automatic recovery was attempted.",
                remote, target
            )
        };
        return Err(invalid(message));
    }
    Ok(true)
}

async fn open_push_up_to_dialog(
    app: &AppHandle,
    state: &AppState,
    args: &Value,
) -> Result<Value, RpcError> {
    let (root, branch, source) = push_up_to_request(args)?;
    let root = require_open_repo(state, &root)?;
    let root_path = Path::new(&root);
    let plan = plan_push_up_to(&state.executor, root_path, &branch, &source).await?;
    let details = format!(
        "Repository: {root}\nLocal branch: {}\nSelected commit: {}\nDestination: {} → {}",
        plan.branch, plan.source, plan.remote, plan.target
    );
    let title = "Push All up to Here";
    let props = dialog::confirm_props(
        title,
        "Push this commit and any missing ancestors to the upstream using the remote’s configured push destination? Later commits are not included.",
        &[("Cancel", true), ("Push", false)],
        Some(&details),
    );
    let confirmation = show_dialog(app, &state.dialogs, "confirm", props, None).await?;
    if confirmation
        .as_ref()
        .and_then(dialog::chosen_button)
        .as_deref()
        == Some("Push")
    {
        require_open_repo(state, &root)?;
    }
    if finish_push_up_to(&state.executor, root_path, &plan, confirmation.as_ref()).await? {
        crate::handlers::ops::after_dialog_operation(app, state, &root).await;
        events::emit_info_toast(
            app,
            title,
            format!("Pushed selected commit to {}/{}.", plan.remote, plan.target),
        );
    }
    Ok(Value::Null)
}

/// Tracking is a per-repository config change, never an active-root fallback or a bulk action.
fn tracked_branch_root(args: &Value) -> Result<String, RpcError> {
    if str_field(args, "type").as_deref() != Some("local")
        || str_list_field(args, "roots").len() > 1
    {
        return Err(invalid("Select a local branch in one repository"));
    }
    str_field(args, "root")
        .filter(|root| !root.trim().is_empty())
        .ok_or_else(|| invalid("Select a local branch in one repository"))
}

struct TrackedBranch {
    pin: checkout::Target,
    tab: Option<String>,
    name: String,
    refs: TrackingRefs,
}

struct TrackingRefs {
    // Short names are for display only. Git may disambiguate by returning
    // "remotes/origin/main" when a tag called "origin/main" exists.
    current: String,
    upstream: String,
    choices: std::collections::BTreeMap<String, String>,
}

fn tracking_changed() -> RpcError {
    invalid(
        "The branch or its upstream changed. Reopen the dialog to review the current references.",
    )
}

async fn tracked_branch_refs(
    state: &AppState,
    pin: &checkout::Target,
    name: &str,
) -> Result<TrackingRefs, RpcError> {
    let full = format!("refs/heads/{name}");
    let output = state
        .executor
        .run(
            Some(Path::new(&pin.root)),
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)%00%(symref)%00%(upstream:short)%00%(upstream)",
                "--",
                &full,
                "refs/remotes",
            ],
        )
        .await?;
    let mut local = None;
    let mut choices = std::collections::BTreeMap::new();
    for line in std::str::from_utf8(&output.stdout)
        .map_err(|_| tracking_changed())?
        .lines()
    {
        let parts: Vec<_> = line.split('\0').collect();
        let [reference, oid, symbolic, short, upstream] = parts.as_slice() else {
            return Err(tracking_changed());
        };
        if !symbolic.is_empty() {
            continue;
        }
        if *reference == full && *oid == pin.hash {
            local = Some((short.to_string(), upstream.to_string()));
        } else if reference.starts_with("refs/remotes/") && !reference.ends_with("/HEAD") {
            choices.insert(reference.to_string(), oid.to_string());
        }
    }
    let (current, upstream) = local.ok_or_else(tracking_changed)?;
    Ok(TrackingRefs {
        current,
        upstream,
        choices,
    })
}

impl TrackedBranch {
    async fn capture(state: &AppState, args: &Value, tab: Option<&str>) -> Result<Self, RpcError> {
        let (pin, full) = checkout::capture_ref(state, args, tab).await?;
        let name = full
            .strip_prefix("refs/heads/")
            .ok_or_else(tracking_changed)?
            .to_owned();
        if engine::is_valid_branch_name(&name).is_some() {
            return Err(tracking_changed());
        }
        let refs = tracked_branch_refs(state, &pin, &name).await?;
        if refs.current != str_field(args, "arg").unwrap_or_default() {
            return Err(tracking_changed());
        }
        Ok(Self {
            pin,
            tab: tab.map(str::to_owned),
            name,
            refs,
        })
    }

    fn props(&self) -> Value {
        let refs = &self.refs;
        let choices: Vec<_> = refs.choices.keys().map(|reference| json!({
            "value":reference, "label":reference.strip_prefix("refs/remotes/").unwrap_or(reference)
        })).collect();
        let initial = refs
            .choices
            .contains_key(&refs.upstream)
            .then_some(&refs.upstream);
        json!({
            "root":self.pin.root, "branch":self.name, "current":refs.current,
            "initial":initial, "choices":choices,
        })
    }

    async fn apply(&self, state: &AppState, payload: &Value) -> Result<(), RpcError> {
        let upstream = str_field(payload, "upstream")
            .filter(|value| !value.is_empty() && value != &self.refs.upstream)
            .ok_or_else(|| invalid("Select a different upstream"))?;
        let expected = self
            .refs
            .choices
            .get(&upstream)
            .ok_or_else(|| invalid("The selected remote branch is unavailable"))?;
        let _guard = state.commit.lock().await;
        self.pin.verify_ref(state, self.tab.as_deref()).await?;
        let root = Path::new(&self.pin.root);
        checkout::tracking_branch(state, root, &upstream).await?;
        let latest = tracked_branch_refs(state, &self.pin, &self.name).await?;
        if latest.upstream != self.refs.upstream || latest.choices.get(&upstream) != Some(expected)
        {
            return Err(tracking_changed());
        }
        rebased_core::ops::branches::track_remote(&state.executor, root, &self.name, &upstream)
            .await?;
        Ok(())
    }
}

async fn open_tracked_branch_dialog(
    app: &AppHandle,
    state: &AppState,
    args: &Value,
    tab: Option<&str>,
) -> Result<Value, RpcError> {
    let target = Arc::new(TrackedBranch::capture(state, args, tab).await?);
    let props = target.props();
    let app_handle = app.clone();
    let methods = dialog::submit_operation(move |payload| {
        let app = app_handle.clone();
        let target = target.clone();
        async move {
            let state = app.state::<AppState>();
            target.apply(&state, &payload).await?;
            crate::handlers::ops::after_dialog_operation(&app, &state, &target.pin.root).await;
            Ok(Value::Null)
        }
    });
    show_dialog(
        app,
        &state.dialogs,
        "ops.trackedBranch",
        props,
        Some(methods),
    )
    .await?;
    Ok(Value::Null)
}

/// `worktree.open` / `worktree.create` of the ref submenus
/// (p2-commit-web-summary.md §2.2).
async fn worktree_action(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    name: &str,
    args: &Value,
    open: bool,
) -> Result<Value, RpcError> {
    if open {
        let worktree = rebased_core::ops::worktrees::worktree_of_branch(
            &state.executor,
            Path::new(root),
            name,
        )
        .await
        .ok_or_else(|| {
            not_found(format!(
                "branch {name} is not checked out in another worktree"
            ))
        })?;
        // The path comes from `git worktree list`; `open --` still keeps it
        // from being parsed as an option.
        crate::handlers::open_trusted_path(&worktree.path)?;
        return Ok(Value::Null);
    }
    let from = str_field(args, "arg").unwrap_or_else(|| name.to_string());
    crate::handlers::branches::open_new_worktree_dialog(app, state, root, &from).await?;
    Ok(Value::Null)
}

// sendCommand nests the clicked row in args.args. Never substitute the active
// repository or the tab's outer root, including for Skip and Abort.
pub(super) fn banner_log_request(
    state: &AppState,
    id: &str,
    args: &Value,
) -> Result<Option<Value>, RpcError> {
    let action = match id {
        "ideagittool.continueOperation" => "continue",
        "ideagittool.skipCommit" => "skip",
        "ideagittool.abortOperation" => "abort",
        _ => return Ok(None),
    };
    let mut target = args["args"].clone();
    let root = target["root"]
        .as_str()
        .filter(|r| !r.trim().is_empty())
        .ok_or_else(|| invalid("Git operation requires a valid repository root"))?;
    require_open_repo(state, root)?;
    target["action"] = json!(action);
    Ok(Some(target))
}

async fn host_command(
    app: &AppHandle,
    state: &AppState,
    tab_id: &str,
    args: &Value,
) -> Result<Value, RpcError> {
    let id = str_field(args, "id").ok_or_else(|| invalid("log.action command requires id"))?;
    if id == "ideagittool.remotes" {
        crate::handlers::ops::open_targeted_remotes_dialog(app, state, &args["args"]).await?;
        return Ok(Value::Null);
    }
    if let Some(params) = banner_log_request(state, &id, args)? {
        return super::commit::operation(app, state, &params).await;
    }
    if id == "ideagittool.fetch" {
        return super::branches::fetch_selected(state, args, Some(tab_id)).await;
    }
    let root = args_root(state, args)?;
    match id.as_str() {
        // `Vcs.Branches` tag submenu: repository-level diff with the
        // working tree (no single file is required).
        "ideagittool.branch.showDiffWithWorkingTree" => {
            let p = args.get("args").cloned().unwrap_or(Value::Null);
            let name = str_field(&p, "name")
                .ok_or_else(|| invalid("showDiffWithWorkingTree requires a branch"))?;
            let address = json!({
                "id": "showDiffWithWorkingTree",
                "name": name,
                "type": str_field(&p, "type").unwrap_or_else(|| "local".to_string()),
                "root": str_field(&p, "root"),
                "path": str_field(&p, "path"),
            });
            branch_action(app, state, &address, None).await
        }
        "ideagittool.compareRefs" => {
            let p = args.get("args").cloned().unwrap_or(Value::Null);
            let target_root = str_field(&p, "root").unwrap_or(root);
            let left = str_field(&p, "ref").unwrap_or_else(|| "HEAD".into());
            let right = str_field(&p, "with").unwrap_or_else(|| "WORKTREE".into());
            if let Some(req) = resolve_compare_refs_request(
                state,
                &target_root,
                str_field(&p, "path").as_deref(),
                &left,
                &right,
            )
            .await?
            {
                windows::open_diff_window(app, &req)?;
            }
            Ok(Value::Null)
        }
        // UI-level commands (the shell owns those views).
        other @ ("ideagittool.commit"
        | "ideagittool.push"
        | "ideagittool.updateProject"
        | "ideagittool.interactiveRebase"
        | "ideagittool.checkoutTagOrRevision"
        | "ideagittool.compareRefs.files") => Err(crate::errors::unsupported(format!(
            "log.action {other}: host view is owned by the shell"
        ))),
        other => Err(invalid(format!("log.action command: unknown id {other:?}"))),
    }
}

// ---------------------------------------------------------------- commit-edit helpers

/// Build an export from the selected commit, never from local status or index data.
/// An ordinary patch represents a contiguous tree delta. Arbitrary selections
/// cannot use oldest^..newest without silently including unselected commits.
async fn commit_log_patch(state: &AppState, args: &Value) -> Result<String, RpcError> {
    let root = args
        .get("root")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Select commits from one repository for the patch"))?;
    let root = require_open_repo(state, root)?;
    let hashes = args
        .get("hashes")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .ok_or_else(|| invalid("Select commits for the patch"))?;
    let repo = Path::new(&root);
    let exec = &state.executor;
    let mut parents = HashMap::new();
    for hash in hashes {
        let hash = hash
            .as_str()
            .filter(|h| matches!(h.len(), 40 | 64) && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| invalid("Patch export requires full commit hashes"))?;
        if parents.contains_key(hash) {
            return Err(invalid("Patch export requires unique selected commits"));
        }
        let peeled = exec
            .run(
                Some(repo),
                &[
                    "--no-replace-objects",
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{hash}^{{commit}}"),
                ],
            )
            .await
            .map_err(|_| invalid("A selected commit is unavailable in the patch repository"))?;
        if peeled.stdout_utf8().trim() != hash {
            return Err(invalid("Patch export requires the exact selected commits"));
        }
        let out = exec
            .run(
                Some(repo),
                &["--no-replace-objects", "cat-file", "commit", hash],
            )
            .await?;
        let raw = out.stdout_utf8();
        let mut links = raw
            .lines()
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.strip_prefix("parent "));
        let parent = links.next().map(str::to_owned);
        // Preserve the existing first-parent patch for one merge commit.
        // Mixed selections with a merge do not have unambiguous patch scope.
        if links.next().is_some() && hashes.len() > 1 {
            return Err(invalid(
                "Select a merge commit by itself to create its first-parent patch",
            ));
        }
        parents.insert(hash, parent);
    }
    let linked: std::collections::HashSet<_> =
        parents.values().flatten().map(String::as_str).collect();
    let gap = || invalid("Select consecutive commits from one branch to create a patch");
    let mut heads = parents
        .keys()
        .copied()
        .filter(|commit| !linked.contains(commit));
    let newest = heads.next().ok_or_else(gap)?;
    if heads.next().is_some() {
        return Err(gap());
    }
    let mut cursor = newest;
    let mut seen = 1;
    while let Some(parent) = parents[cursor]
        .as_deref()
        .filter(|p| parents.contains_key(p))
    {
        cursor = parent;
        seen += 1;
        if seen > parents.len() {
            return Err(gap());
        }
    }
    if seen != parents.len() {
        return Err(gap());
    }
    let base = match parents[cursor].as_deref() {
        Some(parent) => {
            exec.run(
                Some(repo),
                &[
                    "--no-replace-objects",
                    "cat-file",
                    "-e",
                    &format!("{parent}^{{commit}}"),
                ],
            )
            .await
            .map_err(|_| {
                invalid("The selected commit's parent is unavailable; deepen the repository first")
            })?;
            parent
        }
        None if newest.len() == 40 => rebased_core::log::EMPTY_TREE,
        None => {
            return Err(invalid(
                "Create Patch is unavailable for an initial commit in this Git object format",
            ))
        }
    };
    let result = exec
        .run(
            Some(repo),
            &[
                "--no-replace-objects",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--binary",
                base,
                newest,
                "--",
            ],
        )
        .await?;
    String::from_utf8(result.stdout).map_err(|_| invalid("The selected patch is not valid UTF-8"))
}

async fn changed_files_patch(
    state: &AppState,
    args: &Value,
    changes: &[Change],
) -> Result<String, RpcError> {
    let root = changes
        .first()
        .map(|change| change.root.as_str())
        .ok_or_else(|| invalid("Select files for the patch"))?;
    let root = require_open_repo(state, root)?;
    if changes.iter().any(|change| change.root != root) {
        return Err(invalid("Select patch files from one repository"));
    }
    check_patch_root(args, &root)?;
    let paths = change_paths(changes)?;
    historical_patch(state, &root, args, &paths, true).await
}

async fn file_history_patch(
    state: &AppState,
    tab: &rebased_core::log::service::LogTab,
    args: &Value,
) -> Result<String, RpcError> {
    let (root, path) = tab
        .history_file()
        .await
        .ok_or_else(|| invalid("Select a revision in the original File History tab"))?;
    let root = require_open_repo(state, &root)?;
    check_patch_root(args, &root)?;
    historical_patch(state, &root, args, &[path], false).await
}

fn check_patch_root(args: &Value, root: &str) -> Result<(), RpcError> {
    if let Some(value) = args.get("root").filter(|value| !value.is_null()) {
        if value.as_str() != Some(root) {
            return Err(invalid(
                "Patch repository does not match the selected files",
            ));
        }
    }
    Ok(())
}

async fn historical_patch(
    state: &AppState,
    root: &str,
    args: &Value,
    paths: &[String],
    check_range: bool,
) -> Result<String, RpcError> {
    for path in paths {
        validate_repo_relative_path(root, path)?;
    }
    let Some([hash]) = args
        .get("hashes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    else {
        return Err(invalid("Select exactly one commit for the patch"));
    };
    let hash = hash
        .as_str()
        .filter(|hash| matches!(hash.len(), 40 | 64) && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("Patch export requires a full commit hash"))?;
    // Verify the revision, and reject ambiguous parent views instead of silently choosing.
    let out = state
        .executor
        .run(
            Some(Path::new(root)),
            &["rev-list", "--max-count=1", "--parents", hash, "--"],
        )
        .await?;
    let ids = out.stdout_utf8();
    let mut ids = ids.split_whitespace();
    let commit = ids
        .next()
        .filter(|id| *id == hash)
        .ok_or_else(|| invalid("Patch export requires the exact selected commit"))?;
    let visible_parent = ids.next();
    let raw = state
        .executor
        .run(Some(Path::new(root)), &["cat-file", "commit", commit])
        .await?
        .stdout_utf8();
    let mut parents = raw
        .lines()
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.strip_prefix("parent "));
    let real_parent = parents.next();
    if parents.next().is_some() || ids.next().is_some() {
        return Err(invalid("Create Patch does not support merge commits"));
    }
    if real_parent != visible_parent {
        return Err(invalid(
            "The selected commit's parent is unavailable; deepen the repository first",
        ));
    }
    if real_parent.is_none() && commit.len() != 40 {
        return Err(invalid(
            "Create Patch is unavailable for an initial commit in this Git object format",
        ));
    }
    let parent = real_parent.unwrap_or(rebased_core::log::EMPTY_TREE);
    if check_range
        && (args.get("left").and_then(Value::as_str) != Some(parent)
            || args.get("right").and_then(Value::as_str) != Some(commit))
    {
        return Err(invalid(
            "The selected patch range no longer matches the commit",
        ));
    }
    let commit_service = state.commit.lock().await;
    let result = commit_service
        .create_patch_from_commits(root, &[commit.to_owned()], Some(paths), false)
        .await?;
    if result.base != parent || result.newest != commit {
        return Err(invalid("The selected patch range changed before export"));
    }
    Ok(result.patch)
}

/// Ref kind of a `log.action branch` / `branches.runRef` argument: anything
/// that is neither `tag` nor `remote` is a local branch (frozen default).
fn ref_kind_of(args: &Value) -> rebased_types::branches::BranchRefKind {
    match str_field(args, "type").as_deref() {
        Some("tag") => rebased_types::branches::BranchRefKind::Tag,
        Some("remote") => rebased_types::branches::BranchRefKind::Remote,
        _ => rebased_types::branches::BranchRefKind::Local,
    }
}

/// Last segment of a vendor command id (`ideagittool.branch.checkout` →
/// `checkout`): the Branches popup and the log menus send both spellings.
pub(crate) fn command_id(id: &str) -> &str {
    id.rsplit('.').next().unwrap_or(id)
}

/// Repository-relative paths of the selected changes (all validated).
fn change_paths(changes: &[Change]) -> Result<Vec<String>, RpcError> {
    if changes.is_empty() {
        return Err(invalid("log.action change requires a change"));
    }
    Ok(changes.iter().map(|change| change.path.clone()).collect())
}

/// Ordinary Log comparisons use the menu's captured repository and endpoints, never
/// the active repository or the changes browser's oldest-parent-to-newest range.
async fn log_comparison_request(
    state: &AppState,
    id: &str,
    args: &Value,
) -> Result<DiffWindowRequest, RpcError> {
    let root = args["root"]
        .as_str()
        .ok_or_else(|| invalid("Select a repository to compare"))?;
    let root = require_open_repo(state, root)?;
    let repo = Path::new(&root);
    let exec = &state.executor;
    let hashes: Vec<String> = serde_json::from_value(args["hashes"].clone())
        .map_err(|_| invalid("Select commits to compare"))?;
    let required = if id == "compareVersions" { 2 } else { 1 };
    if hashes.len() != required {
        return Err(invalid("Unexpected number of commits to compare"));
    }
    for hash in &hashes {
        if !matches!(hash.len(), 40 | 64)
            || !hash.bytes().all(|b| b.is_ascii_hexdigit())
            || engine::rev_parse(exec, repo, hash).await.as_deref() != Some(hash.as_str())
        {
            return Err(invalid(
                "The selected commit is unavailable in this repository",
            ));
        }
    }
    let hash = hashes[0].as_str();
    let parent;
    let (left, right) = match id {
        "compareVersions" => (hash, hashes[1].as_str()),
        "compareWithLocal" => (hash, "WORKTREE"),
        "showDiff" => {
            // A shallow boundary can hide a real parent. Only a true root uses the empty tree.
            let raw = exec
                .run(Some(repo), &["cat-file", "commit", hash])
                .await?
                .stdout_utf8();
            let first = raw
                .lines()
                .take_while(|line| !line.is_empty())
                .find_map(|line| line.strip_prefix("parent "));
            parent = match first {
                Some(p)
                    if engine::rev_parse(exec, repo, &format!("{hash}^"))
                        .await
                        .as_deref()
                        == Some(p) =>
                {
                    p.to_owned()
                }
                None if hash.len() == 40 => rebased_core::log::EMPTY_TREE.to_owned(),
                _ => return Err(invalid("The selected commit's parent is unavailable")),
            };
            (parent.as_str(), hash)
        }
        _ => return Err(invalid("Unknown log comparison")),
    };
    let path = args
        .get("path")
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| invalid("Invalid comparison path"))
        })
        .transpose()?;
    checked_comparison_request(state, &root, left, right, path)
        .await?
        .ok_or_else(|| invalid("No changes to compare"))
}

/// A ref and a Log row both need a content-aware name scan and an exact
/// single-file range. A rename cannot be rendered using its new name alone.
async fn checked_comparison_request(
    state: &AppState,
    root: &str,
    left: &str,
    right: &str,
    path: Option<&str>,
) -> Result<Option<DiffWindowRequest>, RpcError> {
    let repo = Path::new(root);
    let exec = &state.executor;
    // Even a read-only name scan can refresh index stat data when file bytes haven't changed.
    let mut diff = vec![
        "--no-optional-locks",
        "-c",
        "diff.autoRefreshIndex=false",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        // Without index refresh, --name-status can report a mere stat change.
        // --numstat checks file contents; immutable tree pairs only need names.
        if right == "WORKTREE" {
            "--numstat"
        } else {
            "--name-status"
        },
        "-z",
        "-M",
        left,
    ];
    if right != "WORKTREE" {
        diff.push(right);
    }
    diff.push("--");
    let out = exec.run(Some(repo), &diff).await?;
    if out.stdout.is_empty() && path.is_none() {
        return Ok(None);
    }
    let names = std::str::from_utf8(&out.stdout)
        .map_err(|_| invalid("Unsupported file name in comparison"))?;
    let path = if right == "WORKTREE" {
        local_comparison_path(names, path)?.to_owned()
    } else {
        let change = rebased_core::log::details::parse_name_status(root, names)
            .into_iter()
            .find(|c| path.is_none_or(|p| p == c.path))
            .ok_or_else(|| invalid("No changes to compare"))?;
        // The standalone viewer reads a single path on both sides.
        if change.old_path.is_some() {
            return Err(invalid(
                "This comparison cannot show a renamed or copied file",
            ));
        }
        change.path
    };
    // A literal Git pathspec also matches descendants. Check only the actual
    // endpoints: a local directory is irrelevant to a purely historical diff.
    let path = path.as_str();
    let absolute = crate::handlers::validate_repo_content_path(root, path)?;
    for revision in [left, right] {
        if revision == "WORKTREE" {
            let index = exec
                .run(
                    Some(repo),
                    &["--literal-pathspecs", "ls-files", "-z", "--", path],
                )
                .await?;
            if absolute.is_dir()
                || (index.stdout.is_empty() && absolute.exists())
                || index
                    .stdout
                    .split(|b| *b == 0)
                    .any(|name| !name.is_empty() && name != path.as_bytes())
            {
                return Err(invalid(
                    "The comparison no longer identifies a single local file",
                ));
            }
        } else {
            let entry = exec
                .run(
                    Some(repo),
                    &["--literal-pathspecs", "ls-tree", "-z", revision, "--", path],
                )
                .await?;
            if !entry.stdout.is_empty()
                && entry.stdout.split(|b| *b == b' ').nth(1) != Some(b"blob".as_slice())
            {
                return Err(invalid(
                    "The comparison path is not a file at this revision",
                ));
            }
        }
    }
    Ok(Some(DiffWindowRequest::diff(root, path, left, right)))
}

/// NUL-delimited numstat: two counters, then a path or an empty field
/// followed by separate old/new paths for a rename or copy.
fn local_comparison_path<'a>(
    output: &'a str,
    requested: Option<&str>,
) -> Result<&'a str, RpcError> {
    let malformed = || invalid("Unexpected comparison output");
    let mut entries = output.split_terminator('\0');
    while let Some(entry) = entries.next() {
        let path = entry.splitn(3, '\t').nth(2).ok_or_else(malformed)?;
        if path.is_empty() {
            let _old = entries.next().ok_or_else(malformed)?;
            let new = entries.next().ok_or_else(malformed)?;
            if requested.is_none_or(|p| p == new) {
                return Err(invalid(
                    "This comparison cannot show a renamed or copied file",
                ));
            }
        } else if requested.is_none_or(|p| p == path) {
            return Ok(path);
        }
    }
    Err(invalid("No changes to compare"))
}

/// Open one file at the captured right endpoint of its repository's range.
/// Only Compare with Local requests a working-tree side.
async fn changed_file_request(
    state: &AppState,
    args: &Value,
    changes: &[Change],
) -> Result<DiffWindowRequest, RpcError> {
    let [change] = changes else {
        return Err(invalid("Select exactly one file to view"));
    };
    let root = str_field(args, "root")
        .ok_or_else(|| invalid("The selected file requires an explicit repository"))?;
    let root = require_open_repo(state, &root)?;
    if change.root != root {
        return Err(invalid("The file belongs to a different repository"));
    }
    let hash = str_field(args, "right")
        .filter(|h| matches!(h.len(), 40 | 64) && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("The selected file requires a historical commit hash"))?;
    if engine::rev_parse(&state.executor, Path::new(&root), &hash)
        .await
        .as_deref()
        != Some(&hash)
    {
        return Err(invalid(
            "The historical commit is not available in the selected repository",
        ));
    }
    match args["id"].as_str() {
        Some("compareWithLocal") => {
            require_local_diff_leaf(state, &root, &change.path).await?;
            Ok(DiffWindowRequest::diff(
                &root,
                &change.path,
                &hash,
                "WORKTREE",
            ))
        }
        // Changed Files Get is explicitly preview-only, unlike File History
        // Get. Restore Selected Files remains the separate confirmed action.
        Some("openRepositoryVersion" | "get") => {
            crate::handlers::validate_repo_content_path(&root, &change.path)?;
            let repo = Path::new(&root);
            let tree = state
                .executor
                .run(
                    Some(repo),
                    &[
                        "--literal-pathspecs",
                        "ls-tree",
                        "-z",
                        &hash,
                        "--",
                        &change.path,
                    ],
                )
                .await?;
            let entry = std::str::from_utf8(&tree.stdout)
                .ok()
                .and_then(|out| out.strip_suffix('\0'))
                .and_then(|line| line.split_once('\t'));
            if !matches!(entry, Some((header, path)) if path == change.path
                && (header.starts_with("100644 blob ") || header.starts_with("100755 blob ")))
            {
                return Err(invalid("No regular file at the selected revision"));
            }
            // Empty stdin, no -w: compute the repository's empty tree id
            // without writing objects, including in SHA-256 repositories.
            let empty = state
                .executor
                .run(Some(repo), &["hash-object", "-t", "tree", "--stdin"])
                .await?;
            Ok(DiffWindowRequest::diff(
                &root,
                &change.path,
                empty.stdout_utf8().trim(),
                &hash,
            ))
        }
        _ => Err(invalid("Unknown changed file preview action")),
    }
}

/// The Git diff view does not include a present untracked leaf; don't
/// silently show the historical file as deleted in that case.
async fn require_local_diff_leaf(state: &AppState, root: &str, path: &str) -> Result<(), RpcError> {
    let absolute = crate::handlers::validate_repo_content_path(root, path)?;
    let present = match std::fs::symlink_metadata(absolute) {
        Ok(meta) if !meta.is_file() => return Err(invalid("The local path is not a regular file")),
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(invalid(format!("Cannot inspect the local file: {error}"))),
    };
    if present {
        let indexed = state
            .executor
            .run(
                Some(Path::new(root)),
                &["--literal-pathspecs", "ls-files", "-z", "--", path],
            )
            .await?;
        if !indexed
            .stdout
            .split(|b| *b == 0)
            .any(|entry| entry == path.as_bytes())
        {
            return Err(invalid(
                "The local file is untracked and cannot be compared by this view",
            ));
        }
    }
    Ok(())
}

/// Bind the before/local comparison to the selected file's historical parent.
async fn compare_before_local_request(
    state: &AppState,
    args: &Value,
    changes: &[Change],
) -> Result<DiffWindowRequest, RpcError> {
    use rebased_types::ChangeStatus::{Copied, Renamed};
    let [change] = changes else {
        return Err(invalid(
            "Select exactly one file to compare before with local",
        ));
    };
    let root = args
        .get("root")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Compare Before with Local requires a repository"))?;
    let root = require_open_repo(state, root)?;
    if change.root != root {
        return Err(invalid("The file belongs to a different repository"));
    }
    let path = &change.path;
    let absolute = crate::handlers::validate_repo_content_path(&root, path)?;
    if absolute.is_dir() {
        return Err(invalid(
            "Compare Before with Local requires a file, not a directory",
        ));
    }
    let Some([hash]) = args
        .get("hashes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    else {
        return Err(invalid(
            "Compare Before with Local requires exactly one selected commit",
        ));
    };
    let hash = hash
        .as_str()
        .filter(|value| {
            matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .ok_or_else(|| invalid("Compare Before with Local requires a full commit hash"))?;
    let repo = Path::new(&root);
    let exec = &state.executor;
    if engine::rev_parse(exec, repo, hash).await.as_deref() != Some(hash)
        || args.get("right").and_then(Value::as_str) != Some(hash)
    {
        return Err(invalid(
            "The selected commit no longer matches the comparison",
        ));
    }
    let raw = exec
        .run(Some(repo), &["cat-file", "commit", hash])
        .await?
        .stdout_utf8();
    let mut parents = raw
        .lines()
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.strip_prefix("parent "));
    let parent = match (parents.next(), parents.next()) {
        (Some(parent), None)
            if engine::rev_parse(exec, repo, &format!("{hash}^"))
                .await
                .as_deref()
                == Some(parent) =>
        {
            parent
        }
        (None, None) if hash.len() == 40 => rebased_core::log::EMPTY_TREE,
        _ => {
            return Err(invalid(
                "The selected commit does not have a single available parent",
            ))
        }
    };
    if args.get("left").and_then(Value::as_str) != Some(parent) {
        return Err(invalid(
            "The selected parent no longer matches the comparison",
        ));
    }
    let files = load_commit_changes(exec, &root, &[hash.to_owned()]).await?;
    let actual = files
        .iter()
        .find(|file| file.path == *path)
        .ok_or_else(|| invalid("The selected file is not in this commit"))?;
    // Standalone Diff currently reads a single path on both sides; the old
    // path in a window request affects display only, not the Git query.
    if actual.old_path.is_some() || matches!(actual.status, Copied | Renamed) {
        return Err(invalid(
            "Compare Before with Local is unavailable for renamed or copied files",
        ));
    }
    let tree = exec
        .run(
            Some(repo),
            &["--literal-pathspecs", "ls-tree", "-z", parent, "--", path],
        )
        .await?;
    if !tree.stdout.is_empty()
        && tree.stdout.split(|byte| *byte == b' ').nth(1) != Some(b"blob".as_slice())
    {
        return Err(invalid(
            "The selected path was not a file in the historical parent",
        ));
    }
    // A literal Git pathspec can still include descendants of a directory.
    let index = exec
        .run(
            Some(repo),
            &["--literal-pathspecs", "ls-files", "-z", "--", path],
        )
        .await?;
    if index
        .stdout
        .split(|byte| *byte == 0)
        .any(|entry| !entry.is_empty() && entry != path.as_bytes())
    {
        return Err(invalid(
            "The selected path no longer identifies a single local file",
        ));
    }
    if index.stdout.is_empty() && absolute.exists() {
        return Err(invalid(
            "The local file is untracked and cannot be compared by this view",
        ));
    }
    Ok(DiffWindowRequest::diff(&root, path, parent, "WORKTREE"))
}

/// Path of a diff / blame / get action: the explicit `path`, otherwise the
/// first changed file of the selected commits (File History rows carry no
/// path of their own).
pub async fn resolve_action_path(
    state: &AppState,
    root: &str,
    args: &Value,
    hashes: &[String],
) -> Result<String, RpcError> {
    if let Some(path) = str_field(args, "path") {
        validate_repo_relative_path(root, &path)?;
        return Ok(path);
    }
    let changes = load_commit_changes(&state.executor, root, hashes).await?;
    changes
        .first()
        .map(|change| change.path.clone())
        .ok_or_else(|| invalid("the commit has no changed file to open"))
}

/// Rejects a revision that could be parsed as a git option.
fn validate_revision_arg(revision: &str) -> Result<(), RpcError> {
    let trimmed = revision.trim();
    if trimmed.is_empty() {
        return Err(invalid("a revision is required"));
    }
    if trimmed.starts_with('-') || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid(format!("invalid revision: {revision:?}")));
    }
    Ok(())
}

/// Refuse all changes if any selected path is dirty or denotes a directory.
async fn ensure_restorable_paths(
    exec: &rebased_core::exec::GitExecutor,
    root: &str,
    revision: &str,
    paths: &[String],
) -> Result<(), RpcError> {
    if paths.is_empty() {
        return Err(invalid("No file is selected"));
    }
    validate_revision_arg(revision)?;
    for path in paths {
        let absolute = crate::handlers::validate_repo_content_path(root, path)?;
        if absolute.is_dir() {
            return Err(invalid(format!("Cannot restore a directory: {path}")));
        }
    }

    let mut source_args = vec!["--literal-pathspecs", "ls-tree", "-z", revision, "--"];
    source_args.extend(paths.iter().map(String::as_str));
    let source = exec.run(Some(Path::new(root)), &source_args).await?;
    let invalid_kind = source
        .stdout
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty())
        .any(|entry| entry.split(|b| *b == b' ').nth(1) != Some(b"blob".as_slice()));
    if invalid_kind {
        return Err(invalid(
            "A selected path is not a file in the source version",
        ));
    }

    // Porcelain status can omit edits to paths with special index flags.
    // Inspect the saved index flags without letting Git mask skip-worktree for
    // sparse-checkout paths present on disk. This override applies to the probe only.
    let mut index_args = vec![
        "--literal-pathspecs",
        "-c",
        "core.sparseCheckout=false",
        "ls-files",
        "-v",
        "-z",
        "--",
    ];
    index_args.extend(paths.iter().map(String::as_str));
    let index = exec.run(Some(Path::new(root)), &index_args).await?;
    let hidden: Vec<_> = index
        .stdout
        .split(|b| *b == 0)
        .filter_map(|entry| match entry {
            [tag, b' ', path @ ..] if tag.is_ascii_lowercase() || *tag == b'S' => {
                Some(String::from_utf8_lossy(path))
            }
            _ => None,
        })
        .collect();
    if !hidden.is_empty() {
        return Err(invalid(format!(
            "No files restored. Git marks the following paths assume-unchanged or skip-worktree:\n{}",
            hidden.join("\n")
        )));
    }

    let mut status_args = vec![
        "--no-optional-locks",
        "--literal-pathspecs",
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--ignored=matching",
        "--ignore-submodules=none",
        "--no-renames",
        "--",
    ];
    status_args.extend(paths.iter().map(String::as_str));
    let status = exec.run(Some(Path::new(root)), &status_args).await?;
    if !status.stdout.is_empty() {
        let dirty: Vec<_> = status
            .stdout
            .split(|b| *b == 0)
            .filter_map(|entry| entry.get(3..))
            .map(String::from_utf8_lossy)
            .collect();
        return Err(invalid(format!(
            "No files restored. Commit or stash local changes to the selected paths first:\n{}",
            dirty.join("\n")
        )));
    }
    Ok(())
}

/// Restores exact working-tree files from a snapshot, leaving the index unchanged.
async fn restore_clean_paths_from(
    exec: &rebased_core::exec::GitExecutor,
    root: &str,
    revision: &str,
    paths: &[String],
) -> Result<(), RpcError> {
    ensure_restorable_paths(exec, root, revision, paths).await?;
    let source = format!("--source={revision}");
    let mut args = vec![
        "--literal-pathspecs",
        "restore",
        &source,
        "--worktree",
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    exec.run(Some(Path::new(root)), &args).await?;
    Ok(())
}

/// Annotate the file bound to the File History tab, not the first changed
/// path of the commit or a path in a newly active repository.
async fn history_annotation_request(
    state: &AppState,
    tab_id: &str,
    args: &Value,
) -> Result<DiffWindowRequest, RpcError> {
    let tab = state
        .log
        .tab(tab_id)
        .ok_or_else(|| not_found(format!("no log tab: {tab_id}")))?;
    let (root, path) = tab.history_file().await.ok_or_else(|| {
        invalid("Annotate requires a single file in its original File History tab")
    })?;
    let root = require_open_repo(state, &root)?;
    if args.get("root").and_then(Value::as_str) != Some(&root)
        || args.get("path").and_then(Value::as_str) != Some(&path)
    {
        return Err(invalid("Annotate does not match its File History tab"));
    }
    crate::handlers::validate_repo_content_path(&root, &path)?;
    let Some([hash]) = args
        .get("hashes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    else {
        return Err(invalid("Annotate requires exactly one selected commit"));
    };
    let hash = hash
        .as_str()
        .filter(|h| matches!(h.len(), 40 | 64) && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("Annotate requires a full commit hash"))?;
    if engine::rev_parse(&state.executor, Path::new(&root), hash)
        .await
        .as_deref()
        != Some(hash)
    {
        return Err(invalid(
            "The selected commit is unavailable in the File History repository",
        ));
    }
    Ok(DiffWindowRequest::blame(&root, &path, Some(hash)))
}

/// File History Get may only replace the file bound to its live history tab.
async fn history_get(state: &AppState, tab_id: &str, args: &Value) -> Result<Value, RpcError> {
    let tab = state
        .log
        .tab(tab_id)
        .ok_or_else(|| not_found(format!("no log tab: {tab_id}")))?;
    let (root, path) = tab
        .history_file()
        .await
        .ok_or_else(|| invalid("Get requires a single file in its original File History tab"))?;
    let root = require_open_repo(state, &root)?;
    for (key, expected) in [("root", root.as_str()), ("path", path.as_str())] {
        if let Some(value) = args.get(key).filter(|value| !value.is_null()) {
            if value.as_str() != Some(expected) {
                return Err(invalid(format!(
                    "Get {key} does not match its File History tab"
                )));
            }
        }
    }
    let hashes = args.get("hashes").and_then(Value::as_array);
    let Some([hash]) = hashes.map(Vec::as_slice) else {
        return Err(invalid("Get requires exactly one selected commit"));
    };
    let hash = hash
        .as_str()
        .filter(|hash| matches!(hash.len(), 40 | 64) && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("Get requires a full commit hash"))?;
    let exec = &state.executor;
    let repo = Path::new(&root);
    let commit = exec
        .run(
            Some(repo),
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{hash}^{{commit}}"),
            ],
        )
        .await?;
    if !String::from_utf8_lossy(&commit.stdout)
        .trim_end()
        .eq_ignore_ascii_case(hash)
    {
        return Err(invalid("Get requires the exact selected commit"));
    }
    // git restore removes an index-tracked file when the source tree lacks it.
    // Get means retrieve a historical file, never delete the current copy.
    let source = exec
        .run(
            Some(repo),
            &["--literal-pathspecs", "ls-tree", "-z", hash, "--", &path],
        )
        .await?;
    if source.stdout.is_empty() {
        return Err(invalid(
            "No file restored: the file does not exist in the selected revision",
        ));
    }
    restore_clean_paths_from(exec, &root, hash, &[path]).await?;
    refresh_repo(state, &root).await;
    Ok(Value::Null)
}

/// First file changed between two revisions (`git diff --name-only -z`),
/// used for repository-level comparisons. Recognizes the `"WORKTREE"` sentinel
/// on either side (matching `rebased_core::log::file_diff`).
pub async fn first_changed_path(
    exec: &rebased_core::exec::GitExecutor,
    root: &str,
    before: &str,
    after: &str,
) -> Result<Option<String>, RpcError> {
    let args: Vec<&str> = match (before == "WORKTREE", after == "WORKTREE") {
        (true, true) => return Ok(None),
        (false, true) => {
            validate_revision_arg(before)?;
            vec![
                "--no-optional-locks",
                "diff",
                "--name-only",
                "-z",
                before,
                "--",
            ]
        }
        (true, false) => {
            validate_revision_arg(after)?;
            vec![
                "--no-optional-locks",
                "diff",
                "--name-only",
                "-z",
                after,
                "--",
            ]
        }
        (false, false) => {
            validate_revision_arg(before)?;
            validate_revision_arg(after)?;
            vec!["diff", "--name-only", "-z", before, after, "--"]
        }
    };
    let out = exec
        .run_with(
            Some(Path::new(root)),
            &args,
            rebased_core::exec::ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    if out.exit_code != 0 {
        return Err(invalid(format!("git diff failed: {}", out.stderr)));
    }
    Ok(out
        .stdout_utf8()
        .split('\0')
        .find(|path| !path.is_empty())
        .map(str::to_string))
}

/// Resolve only the selected full branch/tag name, never Git's short-name DWIM.
async fn typed_ref_commit(
    state: &AppState,
    root: &str,
    name: &str,
    kind: rebased_types::branches::BranchRefKind,
) -> Result<String, RpcError> {
    validate_revision_arg(name)?;
    let full = crate::handlers::branches::full_ref_name_of(name, kind);
    let repo = Path::new(root);
    let target = state
        .executor
        .run_with(
            Some(repo),
            &["show-ref", "--verify", "--hash", "--", &full],
            rebased_core::exec::ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    let raw = target.stdout_utf8();
    let hash = raw.trim();
    if target.exit_code != 0
        || !matches!(hash.len(), 40 | 64)
        || !hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(invalid("The selected ref no longer exists"));
    }
    engine::rev_parse(&state.executor, repo, hash)
        .await
        .ok_or_else(|| invalid("The selected ref does not resolve to a commit"))
}

async fn ref_current_comparison(
    state: &AppState,
    args: &Value,
) -> Result<Option<DiffWindowRequest>, RpcError> {
    use rebased_types::branches::BranchRefKind;
    let stale = || {
        invalid(
            "The comparison's repository, ref or current checkout changed. Refresh and try again.",
        )
    };
    let root = str_field(args, "root").ok_or_else(stale)?;
    let root = require_open_repo(state, &root)?;
    if !args["roots"].is_null() {
        return Err(stale());
    }
    let kind = match args["type"].as_str() {
        Some("local") => BranchRefKind::Local,
        Some("remote") => BranchRefKind::Remote,
        Some("tag") => BranchRefKind::Tag,
        _ => return Err(stale()),
    };
    let name = str_field(args, "name").ok_or_else(stale)?;
    let after = typed_ref_commit(state, &root, &name, kind).await?;
    let repo = state.repos.get(&root).ok_or_else(stale)?;
    repo.load_info().await?;
    let info = repo.info();
    let before = info.head_hash.as_deref().ok_or_else(stale)?;
    if args["expectedHash"].as_str() != Some(after.as_str())
        || args["expectedHead"].as_str() != Some(before)
        || args["currentBranch"].as_str() != info.branch.as_deref()
    {
        return Err(stale());
    }
    checked_comparison_request(
        state,
        &root,
        before,
        &after,
        str_field(args, "path").as_deref(),
    )
    .await
}

/// Bind the typed ref before discovering the first path; a short name
/// can otherwise resolve to a different ref type and drift after opening.
async fn ref_worktree_request(
    state: &AppState,
    root: &str,
    name: &str,
    kind: rebased_types::branches::BranchRefKind,
    path: Option<&str>,
) -> Result<Option<DiffWindowRequest>, RpcError> {
    let root = require_open_repo(state, root)?;
    let oid = typed_ref_commit(state, &root, name, kind).await?;
    let request = checked_comparison_request(state, &root, &oid, "WORKTREE", path).await?;
    if let Some(request) = &request {
        require_local_diff_leaf(state, &root, &request.path).await?;
    }
    Ok(request)
}

/// Validates and builds the diff request for `ideagittool.compareRefs`.
/// When `path` is omitted (e.g. Tag submenu "Compare with <branch>"), falls
/// back to the first changed file of the range; returns `Ok(None)` when the
/// two sides have no file differences.
pub async fn resolve_compare_refs_request(
    state: &AppState,
    root: &str,
    path: Option<&str>,
    left: &str,
    right: &str,
) -> Result<Option<DiffWindowRequest>, RpcError> {
    let root = require_open_repo(state, root)?;
    let resolved_path = match path {
        Some(path) => {
            validate_repo_relative_path(&root, path)?;
            Some(path.to_string())
        }
        None => first_changed_path(&state.executor, &root, left, right).await?,
    };
    Ok(resolved_path.map(|p| DiffWindowRequest::diff(&root, &p, left, right)))
}

/// `InMemoryError` → structured RPC error (conflicts keep their file list).
fn in_memory_error(error: rebased_core::log::in_memory::InMemoryError) -> RpcError {
    match error {
        rebased_core::log::in_memory::InMemoryError::Error(message) => invalid(message),
        rebased_core::log::in_memory::InMemoryError::Conflict(files) => {
            invalid(format!("Merge conflict in {}", files.join(", ")))
        }
    }
}

/// `Drop Selected Changes` (in-memory commit edit; the working tree is only
/// updated to the rewritten history, never rolled back file by file).
#[cfg(test)]
async fn drop_selected_changes(
    state: &AppState,
    root: &str,
    hash: &str,
    changes: &[Change],
) -> Result<Value, RpcError> {
    let result = rebased_core::log::in_memory::drop_selected_changes(
        &state.executor,
        Path::new(root),
        hash,
        changes,
    )
    .await
    .map_err(in_memory_error)?;
    Ok(json!({
        "oldHead": result.old_head,
        "newHead": result.new_head,
        "focus": result.focus,
        "workingTree": result.working_tree,
    }))
}

/// `Extract Selected Changes to Separate Commit…`.
#[cfg(test)]
async fn extract_selected_changes(
    state: &AppState,
    root: &str,
    hash: &str,
    changes: &[Change],
    message: &str,
) -> Result<Value, RpcError> {
    let result = rebased_core::log::in_memory::extract_selected_changes(
        &state.executor,
        Path::new(root),
        hash,
        changes,
        message,
    )
    .await
    .map_err(in_memory_error)?;
    Ok(json!({
        "oldHead": result.old_head,
        "newHead": result.new_head,
        "focus": result.focus,
        "workingTree": result.working_tree,
    }))
}

/// Re-probes one repository after a working-tree / history change.
async fn refresh_repo(state: &AppState, root: &str) {
    if let Some(repo) = state.repos.get(root) {
        let _ = repo.refresh().await;
    }
}

/// `Show in VCS Log`: selects the commit in an open log tab, else opens the
/// main log tab with that commit selected.
async fn show_in_log(state: &AppState, root: &str, hash: &str) -> Result<Value, RpcError> {
    for tab_id in state.log.tab_ids() {
        if let Some(tab) = state.log.tab(&tab_id) {
            if tab.select(hash).await? {
                return Ok(json!({ "tabId": tab_id, "selected": true }));
            }
        }
    }
    let init = open_tab(
        state,
        json!({
            "mode": "log",
            "repoRoots": [root],
            "multi": false,
            "select": hash,
        }),
    )
    .await?;
    Ok(json!({ "tabId": init["tabId"], "selected": true }))
}

// ---------------------------------------------------------------- interactive rebase

#[derive(PartialEq, Eq)]
struct LogStagedRewrite {
    root: String,
    range: Vec<String>,
    subject: String,
    pin: RebasePin,
    staged: Vec<u8>,
    paths: Vec<String>,
    action: &'static str,
}

async fn plan_staged_rewrite(
    state: &AppState,
    tab_id: &str,
    args: &Value,
) -> Result<LogStagedRewrite, RpcError> {
    let action = match args["id"].as_str() {
        Some("fixup") => "Fixup",
        Some("squashInto") => "Squash Into",
        _ => return Err(invalid("Unknown staged rewrite")),
    };
    let plan = plan_interactive_rebase_from_log(state, args).await?;
    let target = &plan.commits[0];
    let tab = state
        .log
        .tab(tab_id)
        .ok_or_else(|| not_found("The original Log tab was closed"))?;
    if tab.loaded_commit_root(&target.hash).await.as_deref() != Some(&plan.root) {
        return Err(invalid(
            "The selected revision no longer belongs to this Log tab",
        ));
    }
    if plan
        .commits
        .iter()
        .any(|c| rebased_core::commit::git_ops::is_autosquash_directive(&c.subject))
    {
        return Err(invalid("The selected range contains an existing autosquash instruction. Resolve it separately first."));
    }
    let staged =
        history::staged_rewrite_diff(&state.executor, Path::new(&plan.root), &plan.pin.head, true)
            .await?;
    let mut parts = staged.split(|b| *b == 0);
    let mut paths = Vec::new();
    while let Some(entry) = parts.next().filter(|entry| !entry.is_empty()) {
        if !matches!(entry.last(), Some(b'A' | b'D' | b'M' | b'T')) {
            return Err(invalid("Resolve the index before rewriting history"));
        }
        let path = parts
            .next()
            .and_then(|path| std::str::from_utf8(path).ok())
            .filter(|path| !path.is_empty())
            .ok_or_else(|| invalid("Could not preview a staged path"))?;
        paths.push(format!("{path:?}"));
    }
    if paths.is_empty() {
        return Err(invalid(
            "Stage the changes to include before rewriting history",
        ));
    }
    Ok(LogStagedRewrite {
        root: plan.root,
        subject: target.subject.clone(),
        range: plan.commits.into_iter().map(|c| c.hash).collect(),
        pin: plan.pin,
        staged,
        paths,
        action,
    })
}

fn staged_rewrite_props(plan: &LogStagedRewrite) -> Value {
    let details = format!(
        "Repository: {:?}\nBranch: {}\nHEAD: {}\nTarget: {} {:?}\nCommits to replay: {}\n\nAll staged paths ({}):\n{}",
        plan.root, plan.pin.branch, plan.pin.head, plan.range[0], plan.subject, plan.range.len(), plan.paths.len(), plan.paths.join("\n")
    );
    dialog::confirm_props(plan.action,
        "Commit ALL staged changes into the selected revision and rewrite this branch? This includes staged files outside the history view. Unstaged changes are not included.",
        &[("Cancel", true), (plan.action, false)], Some(&details))
}

async fn finish_staged_rewrite(
    state: &AppState,
    tab_id: &str,
    args: &Value,
    plan: &LogStagedRewrite,
    confirmation: Option<&Value>,
) -> Result<Option<OperationOutcome>, RpcError> {
    if confirmation.and_then(dialog::chosen_button).as_deref() != Some(plan.action) {
        return Ok(None);
    }
    // Serialize the final checks and writes with Commit/Amend, never the user prompt.
    let guard = state.commit.lock().await;
    if &plan_staged_rewrite(state, tab_id, args).await? != plan {
        return Err(invalid(
            "The staged changes or repository changed. Review the operation again.",
        ));
    }
    verify_log_rebase_head(state, &plan.root, &plan.pin).await?;
    // Fixup/Squash creates a temporary commit *before* running the editor.
    // Refuse unsafe replays here, not after that first write.
    engine::ensure_no_untracked_files(&state.executor, Path::new(&plan.root)).await?;
    let opts = history::InteractiveRebaseOptions {
        pin: Some(plan.pin.clone()),
        // The test executable is not the application CLI. Exercise the real Git
        // sequence editor contract with an isolated wrapper; the Rust entry
        // point's identity checks have separate positive/negative tests.
        #[cfg(test)]
        sequence_editor: Some(pinned_editor_fixture()),
        ..Default::default()
    };
    let result = history::fixup_into(
        &state.executor,
        Path::new(&plan.root),
        &plan.range,
        plan.action == "Squash Into",
        &opts,
        &plan.staged,
    )
    .await;
    drop(guard);
    refresh_repo(state, &plan.root).await;
    let outcome = result.map_err(|error| invalid(format!("Rewrite did not complete. Inspect HEAD, the index and rebase state before continuing: {error}")))?;
    Ok(Some(outcome))
}

#[cfg(test)]
fn pinned_editor_fixture() -> String {
    r#"python3 -c 'import json,pathlib,sys
spec=json.load(open(sys.argv[1]))
todo=pathlib.Path(sys.argv[2])
assert spec["mode"]=="replacePinned"
for name,key in [("orig-head","head"),("head-name","branch"),("onto","base")]:
    if spec["pin"][key] is not None:
        assert (todo.parent/name).read_text()==spec["pin"][key]+"\n"
todo.write_text(spec["todo"])' {spec}"#
        .into()
}

struct LogRebasePlan {
    root: String,
    base: Option<String>,
    commits: Vec<history::RebaseCommit>,
    pin: RebasePin,
}

pub(super) async fn capture_log_rebase_worktree(
    state: &AppState,
    root: &str,
) -> Result<RebaseWorktreePin, RpcError> {
    let repo = Path::new(root);
    let output = state
        .executor
        .run(
            Some(repo),
            &["rev-parse", "--show-toplevel", "--absolute-git-dir"],
        )
        .await?;
    let raw = String::from_utf8(output.stdout)
        .map_err(|_| invalid("Could not identify the rebase worktree path"))?;
    let paths: Vec<_> = raw.lines().collect();
    let [top, git_dir] = paths.as_slice() else {
        return Err(invalid("Could not identify the rebase worktree path"));
    };
    let same_root = std::fs::canonicalize(top)
        .ok()
        .zip(std::fs::canonicalize(repo).ok())
        .is_some_and(|(actual, requested)| actual == requested);
    if !same_root {
        return Err(invalid(
            "The Log repository no longer points to the same Git worktree",
        ));
    }
    Ok(RebaseWorktreePin::capture(repo, Path::new(git_dir))?)
}

async fn verify_log_rebase_head(
    state: &AppState,
    root: &str,
    pin: &RebasePin,
) -> Result<(), RpcError> {
    require_open_repo(state, root)?;
    if capture_log_rebase_worktree(state, root).await? != pin.worktree {
        return Err(invalid(
            "The Git worktree changed. Reopen the Log menu to review the rebase.",
        ));
    }
    let repo = Path::new(root);
    let exec = &state.executor;
    if engine::detect_operation(exec, repo).await != rebased_types::OngoingOperation::None {
        return Err(invalid("Finish the current Git operation before rebasing"));
    }
    let branch = exec
        .run_with(
            Some(repo),
            &["symbolic-ref", "--quiet", "HEAD"],
            rebased_core::exec::ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    if branch.exit_code != 0
        || branch.stdout_utf8().trim_end() != pin.branch
        || engine::rev_parse(exec, repo, "HEAD").await.as_deref() != Some(pin.head.as_str())
    {
        return Err(invalid(
            "The checked-out branch or its tip changed. Reopen the Log menu to review the rebase.",
        ));
    }
    Ok(())
}

async fn plan_interactive_rebase_from_log(
    state: &AppState,
    args: &Value,
) -> Result<LogRebasePlan, RpcError> {
    let root =
        str_field(args, "root").ok_or_else(|| invalid("Select a repository for the rebase"))?;
    let root = require_open_repo(state, &root)?;
    let Some([selected]) = args
        .get("hashes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    else {
        return Err(invalid("Select exactly one commit to rebase from"));
    };
    let valid_hash =
        |hash: &str| matches!(hash.len(), 40 | 64) && hash.bytes().all(|b| b.is_ascii_hexdigit());
    let selected = selected
        .as_str()
        .filter(|value| valid_hash(value))
        .ok_or_else(|| invalid("Select a full commit hash to rebase from"))?;
    let head = str_field(args, "expectedHead")
        .filter(|value| valid_hash(value))
        .ok_or_else(|| invalid("Reopen the Log menu to capture the current branch tip"))?;
    let branch = str_field(args, "expectedBranch")
        .ok_or_else(|| invalid("Select an attached branch to rebase"))?;
    let mut pin = RebasePin {
        worktree: capture_log_rebase_worktree(state, &root).await?,
        branch: format!("refs/heads/{branch}"),
        head,
        base: None,
    };
    verify_log_rebase_head(state, &root, &pin).await?;
    let repo = Path::new(&root);
    let exec = &state.executor;
    if engine::rev_parse(exec, repo, selected).await.as_deref() != Some(selected)
        || !engine::is_ancestor(exec, repo, selected, &pin.head).await
    {
        return Err(invalid("The selected commit is not on the captured branch"));
    }
    // The selected commit is the oldest todo item, not the exclusive upstream.
    // Only a true root may use --root; a shallow boundary must not silently widen.
    let raw = exec
        .run(Some(repo), &["cat-file", "commit", selected])
        .await?
        .stdout_utf8();
    let mut parents = raw
        .lines()
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.strip_prefix("parent "));
    let base = parents.next().map(str::to_owned);
    if parents.next().is_some() {
        return Err(invalid("Rebasing from a merge commit is not supported"));
    }
    if let Some(parent) = &base {
        if engine::rev_parse(exec, repo, &format!("{selected}^"))
            .await
            .as_ref()
            != Some(parent)
        {
            return Err(invalid(
                "The selected commit's parent is unavailable; deepen the repository first",
            ));
        }
    }
    pin.base = base.clone();
    let commits = history::load_rebase_commits(exec, repo, base.as_deref()).await?;
    let mut previous = base.as_deref();
    for commit in &commits {
        if commit
            .parents
            .iter()
            .map(String::as_str)
            .ne(previous.into_iter())
        {
            return Err(invalid(
                "Interactive Rebase from Here requires a linear range",
            ));
        }
        previous = Some(&commit.hash);
    }
    if commits.first().map(|item| item.hash.as_str()) != Some(selected)
        || commits.last().map(|item| item.hash.as_str()) != Some(pin.head.as_str())
    {
        return Err(invalid(
            "The selected rebase range changed. Reopen the Log menu.",
        ));
    }
    verify_log_rebase_head(state, &root, &pin).await?;
    Ok(LogRebasePlan {
        root,
        base,
        commits,
        pin,
    })
}

fn validate_log_rebase_items(items: &[RebaseTodoItem], known: &[String]) -> Result<(), RpcError> {
    use rebased_types::ops::RebaseTodoAction::*;
    if items
        .iter()
        .find(|item| item.action != Drop)
        .is_some_and(|item| matches!(item.action, Squash | Fixup))
    {
        return Err(invalid("Cannot squash or fixup the first retained commit"));
    }
    if items.iter().any(|item| {
        item.action == Reword
            && item
                .message
                .as_deref()
                .is_none_or(|message| message.trim().is_empty())
    }) {
        return Err(invalid("Enter a non-empty commit message before rebasing"));
    }
    let mut remaining: std::collections::HashSet<_> = known.iter().map(String::as_str).collect();
    for item in items {
        // The dialog shows these commits, not free-form commands.
        if matches!(item.action, Exec | Break)
            || !item
                .hash
                .as_deref()
                .is_some_and(|hash| remaining.remove(hash))
        {
            return Err(invalid(
                "The rebase todo does not match the commits shown in the dialog",
            ));
        }
    }
    if !remaining.is_empty() || items.iter().all(|item| item.action == Drop) {
        return Err(invalid(
            "Keep the reviewed commit list; use Drop for individual commits",
        ));
    }
    Ok(())
}

/// Interactive Rebase dialog: loads the commits of `base..HEAD`, opens the
/// `ops.interactiveRebase` dialog and runs the rebase with the submitted
/// todo entries.
pub async fn open_interactive_rebase_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    base: Option<&str>,
) -> Result<(), RpcError> {
    let plan = plan_dialog_rebase(state, root, base).await?;
    show_interactive_rebase_dialog(app, state, plan).await
}

// An upstream can be on a divergent branch. Keep its name for display and
// revalidation, but execute only against the exact commit that was previewed.
async fn plan_dialog_rebase(
    state: &AppState,
    root: &str,
    base: Option<&str>,
) -> Result<LogRebasePlan, RpcError> {
    let repo = state
        .repos
        .get(root)
        .ok_or_else(|| invalid("Select an open repository"))?;
    let info = repo.info();
    let branch = info
        .branch
        .ok_or_else(|| invalid("Select an attached branch to rebase"))?;
    let pin = RebasePin {
        worktree: capture_log_rebase_worktree(state, root).await?,
        branch: format!("refs/heads/{branch}"),
        head: info
            .head_hash
            .ok_or_else(|| invalid("Select a branch with commits"))?,
        base: match base {
            Some(upstream) => Some(
                super::ops::validate_history_revision(state, root, upstream, "The rebase upstream")
                    .await?,
            ),
            None => None,
        },
    };
    verify_log_rebase_head(state, root, &pin).await?;
    let commits =
        history::load_rebase_commits(&state.executor, Path::new(root), pin.base.as_deref()).await?;
    if commits.last().map(|c| &c.hash) != Some(&pin.head)
        || commits.iter().any(|c| c.parents.len() > 1)
        || commits
            .windows(2)
            .any(|pair| pair[1].parents.first() != Some(&pair[0].hash))
    {
        return Err(invalid("Interactive rebase requires a non-empty linear range. Review the upstream and current branch."));
    }
    verify_log_rebase_head(state, root, &pin).await?;
    Ok(LogRebasePlan {
        root: root.into(),
        base: base.map(str::to_owned),
        commits,
        pin,
    })
}

async fn submit_dialog_rebase(
    state: &AppState,
    plan: &LogRebasePlan,
    items: &[RebaseTodoItem],
) -> Result<OperationOutcome, RpcError> {
    let known: Vec<_> = plan.commits.iter().map(|c| c.hash.clone()).collect();
    validate_log_rebase_items(items, &known)?;
    let guard = state.commit.lock().await;
    let root = &plan.root;
    if let Some(base) = &plan.base {
        let current =
            super::ops::validate_history_revision(state, root, base, "The rebase upstream").await?;
        if plan.pin.base.as_ref() != Some(&current) {
            return Err(invalid(
                "The rebase upstream changed. Review the commits again.",
            ));
        }
    }
    verify_log_rebase_head(state, root, &plan.pin).await?;
    // The new base can change ignore rules. A replayed commit can then
    // overwrite an untracked path that neither endpoint even contains.
    engine::ensure_no_untracked_files(&state.executor, Path::new(root)).await?;
    let options = history::InteractiveRebaseOptions {
        pin: Some(plan.pin.clone()),
        extra_args: [
            "--no-update-refs",
            "--no-autostash",
            "--no-rebase-merges",
            "--no-fork-point",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        #[cfg(test)]
        sequence_editor: Some(pinned_editor_fixture()),
        ..Default::default()
    };
    let entries = rebased_core::ops::rebase_editor::entries_from_todo_items(items);
    let result = history::interactive_rebase(
        &state.executor,
        Path::new(root),
        plan.pin.base.as_deref(),
        entries,
        &options,
    )
    .await;
    drop(guard);
    refresh_repo(state, root).await;
    let outcome = result?;
    if matches!(
        outcome,
        OperationOutcome::Error { .. } | OperationOutcome::LocalChanges { .. }
    ) {
        return Err(invalid(outcome.output().to_owned()));
    }
    Ok(outcome)
}

async fn show_interactive_rebase_dialog(
    app: &AppHandle,
    state: &AppState,
    plan: LogRebasePlan,
) -> Result<(), RpcError> {
    let props = json!({
        "root": plan.root,
        "base": plan.base,
        "commits": plan.commits.iter().map(|c| json!({
            "hash": c.hash, "parents": c.parents, "author": c.author,
            "date": c.date, "subject": c.subject, "body": c.body,
        })).collect::<Vec<_>>(),
    });
    let dialog_app = app.clone();
    let plan = Arc::new(plan);
    let methods: DialogMethods = Arc::new(move |dialog_id, method, params| {
        let app = dialog_app.clone();
        let plan = Arc::clone(&plan);
        let root = plan.root.clone();
        Box::pin(async move {
            let state = app.state::<AppState>();
            match method.as_str() {
                // The commits browser of the dialog: changes of the selected
                // commits (`commitChanges { root, hashes }`).
                "commitChanges" => {
                    let changes = rebase_preview::changes(&state, &plan, &params).await?;
                    Ok(DialogStep::Reply(to_json(&changes)?))
                }
                // The standalone view must use the same reviewed row and file,
                // including its actual old path when the row shows a rename.
                "showDiff" => {
                    let request = rebase_preview::request(&state, &plan, &params).await?;
                    if state.dialogs.is_pending(&dialog_id) {
                        windows::open_diff_window(&app, &request)?;
                    }
                    Ok(DialogStep::Reply(Value::Null))
                }
                "submit" => {
                    let items: Vec<RebaseTodoItem> = params
                        .get("entries")
                        .cloned()
                        .map(serde_json::from_value)
                        .transpose()
                        .map_err(|e| invalid(format!("invalid rebase entries: {e}")))?
                        .unwrap_or_default();
                    if items.is_empty() {
                        return Ok(DialogStep::KeepOpen);
                    }
                    let outcome = submit_dialog_rebase(&state, &plan, &items).await?;
                    if !matches!(outcome, engine::OperationOutcome::Success { .. }) {
                        dialog::open_conflicts_if_any(&app, &state, &root).await?;
                    }
                    Ok(DialogStep::Resolve(outcome_json(&outcome)))
                }
                _ => Ok(DialogStep::KeepOpen),
            }
        })
    });
    let _ = show_dialog(
        app,
        &state.dialogs,
        "ops.interactiveRebase",
        props,
        Some(methods),
    )
    .await?;
    Ok(())
}

// ---------------------------------------------------------------- helpers

/// Changes of the commits selected in a dialog (`commitChanges { root, hashes }`
/// of `ops.interactiveRebase` and the Push dialog).
pub async fn load_commit_changes(
    exec: &rebased_core::exec::GitExecutor,
    root: &str,
    hashes: &[String],
) -> Result<Vec<Change>, RpcError> {
    if hashes.is_empty() {
        return Ok(Vec::new());
    }
    let (changes, _, _) =
        rebased_core::log::details::load_changes(exec, Path::new(root), hashes, |_| None).await?;
    Ok(changes)
}

/// Diff request of one change of a commit (`showDiff { change, hash }`): the
/// commit against its first parent.
pub fn commit_diff_request(root: &str, change: &Change, hash: &str) -> DiffWindowRequest {
    let mut request = DiffWindowRequest::diff(root, &change.path, &format!("{hash}^"), hash);
    request.old_path = change.old_path.clone();
    request
}

// ---------------------------------------------------------------- Stage 2 typed commands
//
// The typed commands below wrap the frozen namespace / tab routers. They keep
// `dispatch_namespace` and `dispatch_tab` intact (so `rpc.rs` keeps building
// unchanged) and carry `tabId` as an explicit argument plus a strongly typed
// request struct — no raw `Value` where a concrete shape exists.

async fn call_namespace(
    app: &AppHandle,
    state: &AppState,
    method: &str,
    params: &impl Serialize,
) -> Result<Value, RpcError> {
    let value = serde_json::to_value(params)
        .map_err(|e| RpcError::new("unknown", format!("params serialization failed: {e}")))?;
    dispatch_namespace(app, state, method, Some(value)).await
}

async fn call_tab(
    app: &AppHandle,
    state: &AppState,
    tab_id: &str,
    method: &str,
    params: &impl Serialize,
) -> Result<Value, RpcError> {
    let value = serde_json::to_value(params)
        .map_err(|e| RpcError::new("unknown", format!("params serialization failed: {e}")))?;
    dispatch_tab(app, state, tab_id, method, Some(value)).await
}

fn parse_result<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, RpcError> {
    serde_json::from_value(value)
        .map_err(|e| RpcError::new("unknown", format!("result serialization failed: {e}")))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogOpenTabParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub repo_roots: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub repo_root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub filters: Option<LogFilters>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub paths: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub options: Option<LogOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub refs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub compare: Option<LogCompare>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub multi: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub select: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogCloseTabParams {
    pub tab_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogOpenDiffParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub left: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub right: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub old_path: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogOpenBlameParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub revision: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogPickPathsParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub directories: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogSelectRowParams {
    pub hash: String,
}

/// `log.action { command, args }`: `command` is typed, `args` stays a
/// controlled `serde_json::Value` because the context-menu sub-commands carry
/// many different concrete shapes (Plan B dynamic boundary).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogActionParams {
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub args: Option<Value>,
}

/// Generic bridge to `LogService::dispatch` (rows / details / context /
/// containingBranches / signatures / cherryPicked / myBranches / authors /
/// findCommit / setFilters / setOptions / setSettings / refresh / fileDiff).
/// The engine's method table is a dynamic string router owned by
/// `rebased-core`, so its per-method params stay a controlled `Value`.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogTabCallParams {
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogSelectRowResult {
    pub selected: bool,
}

#[tauri::command]
#[specta::specta]
pub async fn log_open_tab(
    app: AppHandle,
    state: State<'_, AppState>,
    params: LogOpenTabParams,
) -> Result<rebased_types::LogInit, RpcError> {
    parse_result(call_namespace(&app, state.inner(), "openTab", &params).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn log_close_tab(
    app: AppHandle,
    state: State<'_, AppState>,
    params: LogCloseTabParams,
) -> Result<(), RpcError> {
    call_namespace(&app, state.inner(), "closeTab", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn log_open_diff(
    app: AppHandle,
    state: State<'_, AppState>,
    tab_id: String,
    params: LogOpenDiffParams,
) -> Result<(), RpcError> {
    call_tab(&app, state.inner(), &tab_id, "openDiff", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn log_open_blame(
    app: AppHandle,
    state: State<'_, AppState>,
    tab_id: String,
    params: LogOpenBlameParams,
) -> Result<(), RpcError> {
    call_tab(&app, state.inner(), &tab_id, "openBlame", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn log_pick_paths(
    app: AppHandle,
    state: State<'_, AppState>,
    tab_id: String,
    params: LogPickPathsParams,
) -> Result<Option<Vec<String>>, RpcError> {
    parse_result(call_tab(&app, state.inner(), &tab_id, "pickPaths", &params).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn log_select_row(
    app: AppHandle,
    state: State<'_, AppState>,
    tab_id: String,
    params: LogSelectRowParams,
) -> Result<LogSelectRowResult, RpcError> {
    parse_result(call_tab(&app, state.inner(), &tab_id, "selectRow", &params).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn log_action(
    app: AppHandle,
    state: State<'_, AppState>,
    tab_id: String,
    params: LogActionParams,
) -> Result<Value, RpcError> {
    call_tab(&app, state.inner(), &tab_id, "action", &params).await
}

#[tauri::command]
#[specta::specta]
pub async fn log_tab_call(
    state: State<'_, AppState>,
    tab_id: String,
    params: LogTabCallParams,
) -> Result<Value, RpcError> {
    let value = params.params.unwrap_or_else(|| json!({}));
    tab_call(state.inner(), &tab_id, &params.method, value).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support;
    use crate::test_state;
    use rebased_types::branches::BranchRefKind;

    #[tokio::test]
    async fn continue_log_root_prefers_the_clicked_open_repo_and_rejects_bad_roots() {
        let active = test_support::init_repo("continue-active");
        let clicked = test_support::init_repo("continue-clicked");
        let unopened = test_support::init_repo("continue-unopened");
        let state = test_state();
        let active = state.repos.open(active.as_path()).await.unwrap().unwrap();
        let clicked = state.repos.open(clicked.as_path()).await.unwrap().unwrap();
        let active = active.root().to_string_lossy().into_owned();
        let clicked = clicked.root().to_string_lossy().into_owned();
        state.set_active_root(Some(active.clone()));

        for (id, action) in [
            ("ideagittool.continueOperation", "continue"),
            ("ideagittool.skipCommit", "skip"),
            ("ideagittool.abortOperation", "abort"),
        ] {
            let request = |target: Value| {
                banner_log_request(&state, id, &json!({"root": active, "args": target}))
            };
            assert_eq!(
                request(json!({"root": clicked})).unwrap().unwrap(),
                json!({"action":action, "root":clicked})
            );
            assert!(request(json!({})).is_err());
            for malformed in [Value::Null, json!(" "), json!(5)] {
                assert_eq!(
                    request(json!({"root": malformed})).unwrap_err().code,
                    "invalid"
                );
            }
            assert_eq!(
                request(json!({"root": unopened.as_path()}))
                    .unwrap_err()
                    .code,
                "notFound"
            );
        }
    }

    #[test]
    fn open_tab_requests_map_the_frozen_modes() {
        let state = test_state();
        let p = json!({ "mode": "history", "repoRoots": ["/repo"], "paths": ["a.rs"] });
        let req = open_tab_request(&state, &p).unwrap();
        assert_eq!(req.mode, LogMode::History);
        assert_eq!(req.repo_roots, vec!["/repo".to_string()]);
        assert_eq!(req.filters.paths, vec!["a.rs".to_string()]);
        assert!(!req.multi);

        let p =
            json!({ "mode": "compareRefs", "repoRoot": "/repo", "refs": ["main", "origin/main"] });
        let req = open_tab_request(&state, &p).unwrap();
        assert_eq!(req.mode, LogMode::Compare);
        assert_eq!(
            req.compare,
            Some(LogCompare {
                ref_name: "main".into(),
                with: "origin/main".into(),
            })
        );
    }

    #[test]
    fn open_tab_requires_a_repository() {
        let state = test_state();
        let err = open_tab_request(&state, &json!({})).err().unwrap();
        assert_eq!(err.code, "notFound");
    }

    #[test]
    fn worktree_sentinels_normalize() {
        assert_eq!(normalize_revision("LOCAL"), "WORKTREE");
        assert_eq!(normalize_revision(""), "WORKTREE");
        assert_eq!(normalize_revision("HEAD~1"), "HEAD~1");
    }

    #[test]
    fn change_keys_resolve_inside_a_view_state() {
        use crate::handlers::split_change_key;
        use rebased_types::ChangeStatus;
        let change = Change {
            root: "/r".into(),
            path: "a.rs".into(),
            old_path: None,
            status: ChangeStatus::Modified,
            index: None,
            work_tree: None,
            additions: None,
            deletions: None,
            binary: None,
        };
        let state = rebased_types::CommitViewState {
            repos: Vec::new(),
            changelists: Vec::new(),
            unversioned: Vec::new(),
            ignored: Vec::new(),
            conflicts: Vec::new(),
            included: Vec::new(),
            settings: serde_json::from_value(json!({
                "groupByDirectory": false,
                "groupByRepository": true,
                "showIgnored": false,
                "doubleClick": "diff",
                "showDiffPreview": false,
                "showRecycledShelves": false,
            }))
            .unwrap(),
            options: serde_json::from_value(json!({
                "author": "", "signOff": false, "extraMoveCommit": false
            }))
            .unwrap(),
            shelves: Vec::new(),
            stashes: Vec::new(),
            message_history: Vec::new(),
            loading: false,
        };
        // Not part of the view state → no match.
        assert!(crate::handlers::changes_for_keys(
            &state,
            &[rebased_core::commit::change_key_of(&change)]
        )
        .is_empty());
        assert_eq!(
            split_change_key(&format!("/r\u{0}a.rs")),
            Some(("/r".to_string(), "a.rs".to_string()))
        );
    }

    fn staged_snapshot(repo: &Path) -> (String, String, String, Vec<u8>, Vec<u8>) {
        (
            test_support::git(repo, &["show-ref", "--head"]),
            test_support::git(repo, &["reflog", "--format=%H"]),
            test_support::git(repo, &["ls-files", "--stage"]),
            std::fs::read(repo.join("target.txt")).unwrap(),
            std::fs::read(repo.join("a.txt")).unwrap(),
        )
    }

    async fn staged_rewrite_tab(state: &AppState, repo: &Path, mode: &str) -> String {
        let root = repo.canonicalize().unwrap().to_string_lossy().into_owned();
        crate::handlers::app::open_repo(state, &root).await.unwrap();
        let paths = if mode == "history" {
            vec!["target.txt"]
        } else {
            vec![]
        };
        let init = open_tab(
            state,
            json!({"repoRoots":[root], "mode":mode, "paths":paths}),
        )
        .await
        .unwrap();
        let id = init["tabId"].as_str().unwrap();
        let rows = state.log.tab(id).unwrap().rows(0, 50).await;
        assert!(!rows.rows.is_empty());
        id.to_string()
    }

    #[tokio::test]
    async fn staged_rewrite_confirms_exact_history_row_and_all_index_paths_before_any_write() {
        use test_support::{commit_all, git, write};
        for (mode, id, button) in [
            ("history", "squashInto", "Squash Into"),
            ("log", "fixup", "Fixup"),
        ] {
            let mut cleanup = test_support::Cleanup::new();
            let repo = cleanup.repo("staged-selected");
            write(&repo, "target.txt", "before\n");
            write(&repo, "sibling.txt", "sibling\n");
            commit_all(&repo, "selected target");
            let target = git(&repo, &["rev-parse", "HEAD"]);
            write(&repo, "later.txt", "later\n");
            commit_all(&repo, "later");
            let head = git(&repo, &["rev-parse", "HEAD"]);
            git(&repo, &["branch", "leave-alone", target.trim()]);
            git(&repo, &["config", "rebase.updateRefs", "true"]);
            let other = cleanup.dir("staged-active");
            git(
                &other,
                &[
                    "clone",
                    "--quiet",
                    "--template=",
                    "--no-hardlinks",
                    repo.to_str().unwrap(),
                    ".",
                ],
            );
            for dir in [&repo, &other] {
                git(dir, &["config", "core.hooksPath", "/dev/null"]);
                write(dir, "target.txt", "approved\n");
                write(dir, "other staged.txt", "new file\n");
                git(dir, &["add", "--", "target.txt", "other staged.txt"]);
                write(dir, "a.txt", "unstaged\n");
            }
            let state = test_state();
            let tab = staged_rewrite_tab(&state, &repo, mode).await;
            let other_tab = staged_rewrite_tab(&state, &other, mode).await;
            let root = repo.canonicalize().unwrap().to_string_lossy().into_owned();
            let active = other.canonicalize().unwrap().to_string_lossy().into_owned();
            crate::handlers::app::set_active_repo(&state, &active).unwrap();
            let args = json!({"id":id, "root":root,"expectedHead":head.trim(),"expectedBranch":"main","hashes":[target.trim()]});
            let before = staged_snapshot(&repo);
            let untouched = staged_snapshot(&other);
            assert!(
                plan_staged_rewrite(&state, &tab, &json!({"id":id,"hashes":[target.trim()]}))
                    .await
                    .is_err()
            );
            assert!(plan_staged_rewrite(&state, &other_tab, &args)
                .await
                .is_err());
            let index = std::fs::read(repo.join(".git/index")).unwrap();
            let plan = plan_staged_rewrite(&state, &tab, &args).await.unwrap();
            let props = staged_rewrite_props(&plan);
            assert_eq!(
                props["buttons"][0],
                json!({"id":"Cancel","label":"Cancel","primary":true})
            );
            assert_eq!(props["buttons"][1]["id"], button);
            let details = props["details"].as_str().unwrap();
            for text in [
                &root,
                head.trim(),
                target.trim(),
                "refs/heads/main",
                "target.txt",
                "other staged.txt",
            ] {
                assert!(details.contains(text), "{details}");
            }
            assert!(!details.contains("sibling.txt"));
            for response in [
                None,
                Some(json!({"button":"Cancel"})),
                Some(json!({"button":"Unknown"})),
            ] {
                assert!(
                    finish_staged_rewrite(&state, &tab, &args, &plan, response.as_ref())
                        .await
                        .unwrap()
                        .is_none()
                );
            }
            assert_eq!(std::fs::read(repo.join(".git/index")).unwrap(), index);
            assert_eq!(staged_snapshot(&repo), before);
            let answer = json!({"button":button});
            let outcome = finish_staged_rewrite(&state, &tab, &args, &plan, Some(&answer))
                .await
                .unwrap()
                .unwrap();
            assert!(outcome.is_success(), "{outcome:?}");
            assert_eq!(
                git(&repo, &["log", "--format=%s"]),
                "later\nselected target\ninitial\n"
            );
            assert_eq!(git(&repo, &["show", "HEAD~1:target.txt"]), "approved\n");
            assert_eq!(
                git(&repo, &["show", "HEAD~1:other staged.txt"]),
                "new file\n"
            );
            assert_eq!(git(&repo, &["show", "HEAD~1:sibling.txt"]), "sibling\n");
            assert_eq!(git(&repo, &["show", "HEAD:later.txt"]), "later\n");
            assert_eq!(git(&repo, &["rev-parse", "leave-alone"]), target);
            assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]), "");
            assert_eq!(std::fs::read(repo.join("a.txt")).unwrap(), b"unstaged\n");
            assert_eq!(staged_snapshot(&other), untouched);
        }
    }

    #[tokio::test]
    async fn staged_rewrite_rejects_stale_branch_tip_same_path_and_existing_directives_before_commit(
    ) {
        use test_support::{commit_all, git, write};
        let mut cleanup = test_support::Cleanup::new();
        let repo = cleanup.repo("staged-stale");
        let root = repo.canonicalize().unwrap().to_string_lossy().into_owned();
        write(&repo, "target.txt", "original\n");
        commit_all(&repo, "target");
        let sha = git(&repo, &["rev-parse", "HEAD"]);
        let state = test_state();
        let tab = staged_rewrite_tab(&state, &repo, "history").await;
        let mut args = json!({"id":"fixup","root":root,"expectedHead":sha.trim(),"expectedBranch":"main","hashes":[sha.trim()]});
        assert!(plan_staged_rewrite(&state, &tab, &args).await.is_err());
        write(&repo, "target.txt", "first\n");
        git(&repo, &["add", "target.txt"]);
        let plan = plan_staged_rewrite(&state, &tab, &args).await.unwrap();
        git(&repo, &["branch", "other"]);
        for change in ["branch", "content", "head"] {
            match change {
                "branch" => {
                    git(&repo, &["switch", "-q", "other"]);
                }
                "content" => {
                    git(&repo, &["switch", "-q", "main"]);
                    write(&repo, "target.txt", "second\n");
                    git(&repo, &["add", "target.txt"]);
                }
                _ => {
                    write(&repo, "target.txt", "first\n");
                    git(&repo, &["add", "target.txt"]);
                    write(&repo, "later.txt", "later\n");
                    git(&repo, &["add", "later.txt"]);
                    git(
                        &repo,
                        &[
                            "commit",
                            "-q",
                            "--only",
                            "-m",
                            "fixup! target",
                            "--",
                            "later.txt",
                        ],
                    );
                }
            }
            let before = staged_snapshot(&repo);
            assert!(finish_staged_rewrite(
                &state,
                &tab,
                &args,
                &plan,
                Some(&json!({"button":"Fixup"}))
            )
            .await
            .is_err());
            assert_eq!(staged_snapshot(&repo), before, "{change}");
        }
        args["expectedHead"] = json!(git(&repo, &["rev-parse", "HEAD"]).trim());
        let before = staged_snapshot(&repo);
        let error = plan_staged_rewrite(&state, &tab, &args)
            .await
            .err()
            .unwrap();
        assert!(error.message.contains("autosquash"), "{}", error.message);
        assert_eq!(staged_snapshot(&repo), before);
    }

    #[tokio::test]
    async fn staged_rewrite_conflict_stops_after_one_temporary_commit() {
        use test_support::{commit_all, git, write};
        let mut cleanup = test_support::Cleanup::new();
        let repo = cleanup.repo("staged-conflict");
        git(&repo, &["config", "core.hooksPath", "/dev/null"]);
        let root = repo.canonicalize().unwrap().to_string_lossy().into_owned();
        write(&repo, "target.txt", "original\n");
        commit_all(&repo, "target");
        let target = git(&repo, &["rev-parse", "HEAD"]);
        write(&repo, "target.txt", "later\n");
        commit_all(&repo, "later");
        let head = git(&repo, &["rev-parse", "HEAD"]);
        write(&repo, "target.txt", "staged\n");
        git(&repo, &["add", "target.txt"]);
        let state = test_state();
        let tab = staged_rewrite_tab(&state, &repo, "log").await;
        let args = json!({"id":"fixup","root":root,"expectedHead":head.trim(),"expectedBranch":"main","hashes":[target.trim()]});
        let plan = plan_staged_rewrite(&state, &tab, &args).await.unwrap();
        let answer = json!({"button":"Fixup"});
        let outcome = finish_staged_rewrite(&state, &tab, &args, &plan, Some(&answer))
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(outcome, OperationOutcome::Conflicts { .. }),
            "{outcome:?}"
        );
        assert_eq!(git(&repo, &["rev-parse", "main^"]), head);
        assert_eq!(git(&repo, &["show", "main:target.txt"]), "staged\n");
        let stopped = staged_snapshot(&repo);
        assert!(
            finish_staged_rewrite(&state, &tab, &args, &plan, Some(&answer))
                .await
                .is_err()
        );
        assert_eq!(staged_snapshot(&repo), stopped);
    }

    #[tokio::test]
    async fn dialog_rebase_blocks_a_path_that_only_becomes_ignored_during_replay() {
        use test_support::{commit_all, git, write, Cleanup};
        let mut cleanup = Cleanup::new();
        let repo = cleanup.repo("dialog-replay").canonicalize().unwrap();
        git(&repo, &["switch", "-c", "incoming"]);
        write(&repo, ".gitignore", "secret\n");
        commit_all(&repo, "incoming ignore rule");
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["switch", "main"]);
        write(&repo, "secret", "old tracked bytes");
        commit_all(&repo, "add");
        git(&repo, &["mv", "secret", "archived"]);
        commit_all(&repo, "archive");

        let state = test_state();
        let root = repo.to_str().unwrap();
        crate::handlers::app::open_repo(&state, root).await.unwrap();
        let plan = plan_dialog_rebase(&state, root, Some("refs/heads/incoming"))
            .await
            .unwrap();
        let items = serde_json::from_value::<Vec<RebaseTodoItem>>(json!([
            {"hash":plan.commits[0].hash,"action":"pick"},
            {"hash":plan.commits[1].hash,"action":"pick"}
        ]))
        .unwrap();
        // Created after the preview. Neither tip tracks this path; the
        // initial reset changes which files Git treats as safe to overwrite.
        write(&repo, "secret", "only local copy");
        let snapshot = || {
            (
                git(&repo, &["show-ref", "--head"]),
                std::fs::read(repo.join(".git/index")).unwrap(),
                std::fs::read(repo.join("archived")).unwrap(),
                std::fs::read(repo.join("secret")).ok(),
            )
        };
        let before = snapshot();
        let result = submit_dialog_rebase(&state, &plan, &items).await;
        assert_eq!(
            std::fs::read(repo.join("secret")).ok().as_deref(),
            Some(&b"only local copy"[..])
        );
        assert!(result.unwrap_err().message.contains("untracked"));
        assert_eq!(snapshot(), before);
        assert!(!repo.join(".git/rebase-merge").exists());

        std::fs::rename(
            repo.join("secret"),
            cleanup.dir("moved").join("saved-secret"),
        )
        .unwrap();
        let outcome = submit_dialog_rebase(&state, &plan, &items).await.unwrap();
        assert!(outcome.is_success(), "{outcome:?}");
        assert_eq!(git(&repo, &["rev-parse", "HEAD~2"]), base);
        assert_eq!(
            std::fs::read(repo.join("archived")).unwrap(),
            b"old tracked bytes"
        );
    }

    #[tokio::test]
    async fn staged_rewrite_checks_ignored_paths_before_creating_the_temporary_commit() {
        use test_support::{commit_all, git, write, Cleanup};
        let mut cleanup = Cleanup::new();
        let repo = cleanup.repo("staged-untracked").canonicalize().unwrap();
        write(&repo, "target.txt", "before");
        write(&repo, ".gitignore", "secret\n");
        commit_all(&repo, "base with ignore rule");
        write(&repo, ".gitignore", "# now visible\n");
        write(&repo, "secret", "historical");
        commit_all(&repo, "target");
        let target = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["mv", "secret", "archived"]);
        commit_all(&repo, "archive");
        let head = git(&repo, &["rev-parse", "HEAD"]);
        write(&repo, "target.txt", "staged");
        git(&repo, &["add", "target.txt"]);
        let state = test_state();
        let tab = staged_rewrite_tab(&state, &repo, "log").await;
        let args = json!({"id":"fixup","root":repo.to_str().unwrap(),"expectedHead":head.trim(),"expectedBranch":"main","hashes":[target.trim()]});
        let plan = plan_staged_rewrite(&state, &tab, &args).await.unwrap();
        write(&repo, "secret", "local-only");
        let before = staged_snapshot(&repo);
        let index = std::fs::read(repo.join(".git/index")).unwrap();
        assert!(finish_staged_rewrite(
            &state,
            &tab,
            &args,
            &plan,
            Some(&json!({"button":"Cancel"}))
        )
        .await
        .unwrap()
        .is_none());
        assert_eq!(staged_snapshot(&repo), before);
        let error =
            finish_staged_rewrite(&state, &tab, &args, &plan, Some(&json!({"button":"Fixup"})))
                .await
                .unwrap_err();
        assert!(error.message.contains("untracked"), "{error:?}");
        assert_eq!(staged_snapshot(&repo), before);
        assert_eq!(std::fs::read(repo.join(".git/index")).unwrap(), index);
        assert_eq!(std::fs::read(repo.join("secret")).unwrap(), b"local-only");
        assert!(!repo.join(".git/rebase-merge").exists());
    }

    #[tokio::test]
    async fn dialog_rebase_does_not_rewrite_a_replacement_checkout() {
        use test_support::{commit_all, git, write, Cleanup};
        let mut cleanup = Cleanup::new();
        let state = test_state();
        let a = cleanup.repo("dialog-todo").canonicalize().unwrap();
        let root = a.to_str().unwrap();
        git(&a, &["checkout", "-qb", "feature"]);
        for name in ["first", "second", "third"] {
            write(&a, name, name);
            commit_all(&a, name);
        }
        git(&a, &["branch", "sibling"]);
        git(&a, &["checkout", "-q", "main"]);
        write(&a, "upstream", "A");
        commit_all(&a, "upstream");
        git(&a, &["checkout", "-q", "feature"]);
        crate::handlers::app::open_repo(&state, root).await.unwrap();
        let base = Some("refs/heads/main");
        let plan = plan_dialog_rebase(&state, root, base).await.unwrap();
        let known: Vec<String> = plan.commits.iter().map(|c| c.hash.clone()).collect();
        let items = serde_json::from_value::<Vec<RebaseTodoItem>>(json!([
            {"hash":known[1], "action":"pick"},
            {"hash":known[0], "action":"reword","message":"first revised\n\nbody one"},
            {"hash":known[2], "action":"drop"}
        ]))
        .unwrap();
        for action in [
            rebased_types::ops::RebaseTodoAction::Fixup,
            rebased_types::ops::RebaseTodoAction::Squash,
        ] {
            let mut invalid = items.clone();
            invalid[0].action = rebased_types::ops::RebaseTodoAction::Drop;
            invalid[1].action = action;
            invalid[2].action = rebased_types::ops::RebaseTodoAction::Pick;
            assert!(validate_log_rebase_items(&invalid, &known).is_err());
        }
        git(&a, &["checkout", "-q", "sibling"]);
        let before = git(&a, &["show-ref", "--head"]);
        let result = submit_dialog_rebase(&state, &plan, &items).await;
        assert_eq!(git(&a, &["show-ref", "--head"]), before);
        assert!(result.is_err());
        git(&a, &["checkout", "-q", "feature"]);
        let original_base = git(&a, &["rev-parse", "main"]);
        git(&a, &["branch", "-f", "main", "main^"]);
        let moved = git(&a, &["show-ref", "--head"]);
        assert!(submit_dialog_rebase(&state, &plan, &items).await.is_err());
        assert_eq!(git(&a, &["show-ref", "--head"]), moved);
        git(&a, &["branch", "-f", "main", original_base.trim()]);
        git(&a, &["config", "rebase.updateRefs", "true"]);
        git(&a, &["config", "rebase.autoStash", "true"]);
        git(&a, &["branch", "neighbor", "HEAD^"]);
        let b = cleanup.repo("dialog-other").canonicalize().unwrap();
        write(&b, "a.txt", "unrelated\n");
        git(&b, &["add", "a.txt"]);
        write(&b, "a.txt", "unstaged\n");
        crate::handlers::app::open_repo(&state, b.to_str().unwrap())
            .await
            .unwrap();
        let snapshot = |dir: &Path| {
            (
                git(dir, &["show-ref", "--head"]),
                git(dir, &["ls-files", "--stage"]),
                std::fs::read(dir.join("a.txt")).unwrap(),
            )
        };
        let untouched = snapshot(&b);
        write(&a, "a.txt", "unsubmitted\n");
        let dirty = snapshot(&a);
        assert!(submit_dialog_rebase(&state, &plan, &items).await.is_err());
        assert_eq!(snapshot(&a), dirty);
        assert_eq!(git(&a, &["stash", "list"]), "");
        write(&a, "a.txt", "hello\n");
        let result = submit_dialog_rebase(&state, &plan, &items).await.unwrap();
        assert!(result.is_success(), "{}", result.output());
        assert_eq!(
            git(&a, &["log", "--format=%s", "main..HEAD"]).trim(),
            "first revised\nsecond"
        );
        assert_eq!(
            git(&a, &["log", "-1", "--format=%B"]).trim(),
            "first revised\n\nbody one"
        );
        assert_eq!(git(&a, &["rev-parse", "HEAD~2"]), original_base);
        assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "feature");
        assert_eq!(git(&a, &["rev-parse", "sibling"]).trim(), known[2]);
        assert_eq!(git(&a, &["rev-parse", "neighbor"]).trim(), known[1]);
        assert_eq!(
            git(&a, &["ls-tree", "--name-only", "HEAD"]).trim(),
            "a.txt\nfirst\nsecond\nupstream"
        );
        assert_eq!(git(&a, &["show", "HEAD:upstream"]), "A");
        assert_eq!(git(&a, &["show", "HEAD:first"]), "first");
        assert_eq!(git(&a, &["show", "HEAD:second"]), "second");
        assert!(git(&a, &["status", "--porcelain"]).is_empty());
        assert_eq!(snapshot(&b), untouched);
    }

    #[tokio::test]
    async fn log_rebase_preview_is_selected_inclusive_and_pinned_to_the_originating_branch() {
        use rebased_types::ops::RebaseTodoAction::{Drop, Pick};
        let mut cleanup = test_support::Cleanup::new();
        let selected_repo = cleanup.repo("log-rebase-selected");
        let active_repo = cleanup.repo("log-rebase-active");
        let initial = test_support::git(&selected_repo, &["rev-parse", "HEAD"]);
        test_support::write(&selected_repo, "a.txt", "selected revision\n");
        test_support::commit_all(&selected_repo, "selected revision");
        let selected = test_support::git(&selected_repo, &["rev-parse", "HEAD"]);
        test_support::write(&selected_repo, "a.txt", "tip revision\n");
        test_support::commit_all(&selected_repo, "tip revision");
        let tip = test_support::git(&selected_repo, &["rev-parse", "HEAD"]);
        let branch = test_support::git(&selected_repo, &["symbolic-ref", "--short", "HEAD"]);
        test_support::write(&active_repo, "a.txt", "unrelated repo revision\n");
        test_support::commit_all(&active_repo, "unrelated repo revision");
        let active_tip = test_support::git(&active_repo, &["rev-parse", "HEAD"]);
        assert_eq!(
            test_support::git(&active_repo, &["symbolic-ref", "--short", "HEAD"]),
            branch
        );
        let index = std::fs::read(selected_repo.join(".git/index")).unwrap();
        let root = selected_repo
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let active_root = active_repo
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        crate::handlers::app::open_repo(&state, &active_root)
            .await
            .unwrap();
        crate::handlers::app::set_active_repo(&state, &active_root).unwrap();
        assert_eq!(
            history::load_rebase_commits(&state.executor, &selected_repo, None)
                .await
                .unwrap()
                .len(),
            3,
            "old missing-base dialog loaded the whole history"
        );

        let args = json!({
            "root": root, "hashes": [selected.trim()], "expectedHead": tip.trim(), "expectedBranch": branch.trim(),
        });
        let plan = plan_interactive_rebase_from_log(&state, &args)
            .await
            .unwrap();
        assert_eq!(plan.root, root);
        assert_eq!(plan.base.as_deref(), Some(initial.trim()));
        let known: Vec<_> = plan.commits.iter().map(|item| item.hash.clone()).collect();
        assert_eq!(known, vec![selected.trim(), tip.trim()]);
        let item = |action, hash: &str| RebaseTodoItem {
            action,
            hash: Some(hash.into()),
            message: None,
        };
        assert!(validate_log_rebase_items(
            &[item(Pick, tip.trim()), item(Drop, selected.trim())],
            &known
        )
        .is_ok());
        assert!(validate_log_rebase_items(&[item(Pick, tip.trim())], &known).is_err());
        assert!(validate_log_rebase_items(
            &[item(Pick, selected.trim()), item(Pick, selected.trim())],
            &known
        )
        .is_err());
        assert!(validate_log_rebase_items(
            &[item(Pick, selected.trim()), item(Pick, initial.trim())],
            &known
        )
        .is_err());

        for malformed in [
            json!({ "hashes": [selected.trim()], "expectedHead": tip.trim(), "expectedBranch": branch.trim() }),
            json!({ "root": active_root, "hashes": [selected.trim()], "expectedHead": tip.trim(), "expectedBranch": branch.trim() }),
            json!({ "root": root, "hashes": [selected.trim(), tip.trim()], "expectedHead": tip.trim(), "expectedBranch": branch.trim() }),
            json!({ "root": root, "hashes": [active_tip.trim()], "expectedHead": tip.trim(), "expectedBranch": branch.trim() }),
        ] {
            assert!(plan_interactive_rebase_from_log(&state, &malformed)
                .await
                .is_err());
        }
        let root_plan = plan_interactive_rebase_from_log(&state, &json!({
            "root": root, "hashes": [initial.trim()], "expectedHead": tip.trim(), "expectedBranch": branch.trim(),
        })).await.unwrap();
        assert!(root_plan.base.is_none());
        assert_eq!(root_plan.commits.len(), 3);
        assert_eq!(
            std::fs::read(selected_repo.join(".git/index")).unwrap(),
            index
        );
        assert_eq!(
            test_support::git(&selected_repo, &["rev-parse", "HEAD"]),
            tip
        );
        assert_eq!(
            test_support::git(&active_repo, &["rev-parse", "HEAD"]),
            active_tip
        );

        // Same commit on another checked-out branch is still stale, not a license to rewrite it.
        test_support::git(&selected_repo, &["checkout", "-b", "another-branch"]);
        assert!(verify_log_rebase_head(&state, &root, &plan.pin)
            .await
            .is_err());
        test_support::git(&selected_repo, &["checkout", branch.trim()]);
        test_support::write(&selected_repo, "a.txt", "later revision\n");
        test_support::commit_all(&selected_repo, "later revision");
        assert!(verify_log_rebase_head(&state, &root, &plan.pin)
            .await
            .is_err());
        assert!(plan_interactive_rebase_from_log(&state, &args)
            .await
            .is_err());
    }

    /// `ops.interactiveRebase` / `commitChanges`: the dialog's commits
    /// browser gets the real file list of the selected commits.
    #[tokio::test]
    async fn dialog_commit_changes_lists_the_commit_files() {
        let dir = crate::handlers::test_support::init_repo("dialog-changes");
        crate::handlers::test_support::write(&dir, "b.txt", "second\n");
        crate::handlers::test_support::commit_all(&dir, "second");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let hash = crate::handlers::test_support::git(&dir, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let state = test_state();

        let changes = load_commit_changes(&state.executor, &root, &[hash.clone()])
            .await
            .unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "b.txt");
        assert_eq!(changes[0].root, root);

        // No hashes → an empty list (never a serialization failure).
        assert!(load_commit_changes(&state.executor, &root, &[])
            .await
            .unwrap()
            .is_empty());

        // `showDiff` opens the commit against its first parent.
        let parent = format!("{hash}^");
        let request = commit_diff_request(&root, &changes[0], &hash);
        assert_eq!(request.mode, "diff");
        assert_eq!(request.path, "b.txt");
        assert_eq!(request.before.as_deref(), Some(parent.as_str()));
        assert_eq!(request.after.as_deref(), Some(hash.as_str()));
    }

    fn change_at(root: &str, path: &str, status: rebased_types::ChangeStatus) -> Change {
        Change {
            root: root.to_string(),
            path: path.to_string(),
            old_path: None,
            status,
            index: None,
            work_tree: None,
            additions: None,
            deletions: None,
            binary: None,
        }
    }

    #[tokio::test]
    async fn changed_paths_use_each_selected_repository_without_touching_the_clipboard() {
        use rebased_types::ChangeStatus::Modified;
        use test_support::{commit_all, git, write, Cleanup};
        let mut cleanup = Cleanup::new();
        let dirs = ["copy-a", "copy-b"].map(|tag| cleanup.repo(tag).canonicalize().unwrap());
        let [a, b] = dirs.each_ref().map(|p| p.to_string_lossy().into_owned());
        let path = "src/[x] 文件 .txt";
        let state = test_state();
        for root in [&a, &b] {
            write(Path::new(root), path, root);
            commit_all(Path::new(root), "literal path");
            crate::handlers::app::open_repo(&state, root).await.unwrap();
        }
        let tab = open_tab(&state, json!({"repoRoots":[a,b], "multi":true}))
            .await
            .unwrap();
        let id = tab["tabId"].as_str().unwrap();
        crate::handlers::app::set_active_repo(&state, &a).unwrap();
        let snapshot = || {
            dirs.each_ref().map(|dir| {
                (
                    git(dir, &["rev-parse", "HEAD"]),
                    std::fs::read(dir.join(".git/index")).unwrap(),
                    std::fs::read(dir.join(path)).unwrap(),
                )
            })
        };
        let before = snapshot();
        let selected = [
            change_at(&b, path, Modified),
            change_at(&a, "a.txt", Modified),
            change_at(&a, path, Modified),
        ];
        assert_eq!(
            changed_paths_text(&state, id, &selected[..1], true)
                .await
                .unwrap(),
            format!("{b}/{path}")
        );
        assert_eq!(
            changed_paths_text(&state, id, &selected, true)
                .await
                .unwrap(),
            format!("{b}/{path}\n{a}/a.txt\n{a}/{path}")
        );
        assert_eq!(
            changed_paths_text(&state, id, &selected, false)
                .await
                .unwrap(),
            format!("{path}\na.txt\n{path}")
        );
        let only_a = open_tab(&state, json!({"repoRoots":[a]})).await.unwrap();
        let only_a = only_a["tabId"].as_str().unwrap();
        assert!(changed_paths_text(&state, only_a, &selected, true)
            .await
            .is_err());
        assert!(changed_paths_text(&state, id, &[], false).await.is_err());
        for bad in [
            change_at("", path, Modified),
            change_at(&format!("{a}/."), path, Modified),
            change_at(&b, "../a.txt", Modified),
            change_at(&b, "x\ny", Modified),
        ] {
            assert!(
                changed_paths_text(&state, id, &[selected[0].clone(), bad], false)
                    .await
                    .is_err()
            );
        }
        assert_eq!(snapshot(), before);
    }

    /// File History actions carry no `path`: the commit's first changed file
    /// is used instead of failing.
    #[tokio::test]
    async fn action_paths_fall_back_to_the_commit_changes() {
        let dir = crate::handlers::test_support::init_repo("action-path");
        crate::handlers::test_support::write(&dir, "only.txt", "content\n");
        crate::handlers::test_support::commit_all(&dir, "only one file");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let hash = crate::handlers::test_support::git(&dir, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let state = test_state();

        let path = resolve_action_path(&state, &root, &json!({}), &[hash.clone()])
            .await
            .unwrap();
        assert_eq!(path, "only.txt");
        // An explicit path still wins.
        assert_eq!(
            resolve_action_path(
                &state,
                &root,
                &json!({ "path": "only.txt" }),
                &[hash.clone()]
            )
            .await
            .unwrap(),
            "only.txt"
        );
        // A traversal path is rejected even when it is explicit.
        assert!(
            resolve_action_path(&state, &root, &json!({ "path": "../x" }), &[hash])
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn log_comparisons_use_selected_repo_and_paths_changed_between_the_actual_endpoints() {
        use test_support::{commit_all, git, write};
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("log-compare-target");
        let other = cleanup.repo("log-compare-active");
        let rev = |spec: &str| git(&dir, &["rev-parse", spec]).trim().to_owned();
        let initial = rev("HEAD");
        write(&dir, "a.txt", "older-only change\n");
        write(&dir, "z.txt", "older\n");
        write(&dir, "w.txt", "historic\n");
        commit_all(&dir, "older");
        let older = rev("HEAD");
        write(&dir, "z.txt", "newer\n");
        commit_all(&dir, "newer");
        let newer = rev("HEAD");
        write(&dir, "w.txt", "tip\n");
        commit_all(&dir, "tip");
        write(&dir, "w.txt", "index\n");
        git(&dir, &["add", "w.txt"]);
        write(&dir, "w.txt", "worktree\n");
        write(&other, "w.txt", "unrelated\n");
        commit_all(&other, "other tip");
        let state = test_state();
        let target = state.repos.open(&dir).await.unwrap().unwrap();
        let active = state.repos.open(&other).await.unwrap().unwrap();
        let root = target.root().to_string_lossy().into_owned();
        let active = active.root().to_string_lossy().into_owned();
        state.set_active_root(Some(active.clone()));
        let snapshot = |repo: &Path| {
            (
                git(repo, &["show-ref", "--head"]),
                std::fs::read(repo.join(".git/index")).unwrap(),
                std::fs::read(repo.join("w.txt")).unwrap(),
            )
        };
        let before = (snapshot(&dir), snapshot(&other));
        for (id, hashes, path, left, right, expected) in [
            (
                "compareVersions",
                vec![&newer, &older],
                "z.txt",
                newer.as_str(),
                older.as_str(),
                vec!["newer", "older"],
            ),
            (
                "compareWithLocal",
                vec![&newer],
                "w.txt",
                newer.as_str(),
                "WORKTREE",
                vec!["historic", "worktree"],
            ),
            (
                "showDiff",
                vec![&newer],
                "z.txt",
                older.as_str(),
                newer.as_str(),
                vec!["older", "newer"],
            ),
            (
                "showDiff",
                vec![&initial],
                "a.txt",
                rebased_core::log::EMPTY_TREE,
                initial.as_str(),
                vec!["hello"],
            ),
        ] {
            let args = json!({"root": root, "hashes": hashes});
            let request = log_comparison_request(&state, id, &args).await.unwrap();
            assert_eq!(
                request,
                DiffWindowRequest::diff(&root, path, left, right),
                "{id}"
            );
            let diff = state
                .log
                .get_diff(
                    &request.repo_root,
                    &request.path,
                    request.before.as_deref().unwrap(),
                    request.after.as_deref().unwrap(),
                    3,
                )
                .await
                .unwrap();
            let lines: Vec<_> = diff
                .hunks
                .iter()
                .flat_map(|h| &h.lines)
                .map(|line| line.s.as_str())
                .collect();
            assert_eq!(lines, expected, "{id}");
        }
        for args in [
            json!({"hashes": [newer, older]}),
            json!({"root": root, "hashes": [newer]}),
            json!({"root": root, "hashes": [newer, older, initial]}),
            json!({"root": root, "hashes": [newer, "HEAD"]}),
            json!({"root": root, "hashes": [newer, older], "path": "a.txt"}),
            json!({"root": root, "hashes": [newer, git(&other, &["rev-parse", "HEAD"]).trim()]}),
            json!({"root": active, "hashes": [newer, older]}),
        ] {
            assert!(
                log_comparison_request(&state, "compareVersions", &args)
                    .await
                    .is_err(),
                "{args}"
            );
        }
        assert_eq!((snapshot(&dir), snapshot(&other)), before);
    }

    #[tokio::test]
    async fn log_comparisons_refuse_subtrees_only_on_compared_endpoints() {
        use test_support::{commit_all, git, write};
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("log-compare-subtree");
        let head = || git(&dir, &["rev-parse", "HEAD"]).trim().to_owned();
        write(&dir, "item", "old leaf\n");
        commit_all(&dir, "leaf");
        let old = head();
        write(&dir, "item", "new leaf\n");
        commit_all(&dir, "edited leaf");
        let leaf = head();
        git(&dir, &["rm", "-q", "item"]);
        write(&dir, "item/child", "unrelated staged child\n");
        commit_all(&dir, "subtree");
        let tree = head();
        write(&dir, "item/child", "unrelated local child\n");
        let state = test_state();
        let repo = state.repos.open(&dir).await.unwrap().unwrap();
        let root = repo.root().to_string_lossy().into_owned();
        let index = std::fs::read(dir.join(".git/index")).unwrap();
        // A current local directory must not suppress a valid, purely historical file diff.
        let pair = json!({"root": root, "hashes": [old, leaf]});
        let request = log_comparison_request(&state, "compareVersions", &pair)
            .await
            .unwrap();
        assert_eq!(request, DiffWindowRequest::diff(&root, "item", &old, &leaf));
        let diff = state
            .log
            .get_diff(&root, "item", &old, &leaf, 3)
            .await
            .unwrap();
        let lines: Vec<_> = diff
            .hunks
            .iter()
            .flat_map(|h| &h.lines)
            .map(|line| line.s.as_str())
            .collect();
        assert_eq!(lines, ["old leaf", "new leaf"]);

        for (action, hashes) in [
            ("compareWithLocal", vec![&leaf]),
            ("compareVersions", vec![&leaf, &tree]),
            ("compareVersions", vec![&tree, &leaf]),
            ("showDiff", vec![&tree]),
        ] {
            let args = json!({"root": root, "hashes": hashes});
            let result = log_comparison_request(&state, action, &args).await;
            assert!(result.is_err(), "{action}: {result:?}");
        }
        assert_eq!(std::fs::read(dir.join(".git/index")).unwrap(), index);
        assert_eq!(
            std::fs::read(dir.join("item/child")).unwrap(),
            b"unrelated local child\n"
        );
        assert_eq!(head(), tree);
    }

    #[test]
    fn local_comparison_names_keep_nul_boundaries_and_skip_unrequested_renames() {
        let names = "0\t0\t\0old\tname\0new\nname\0-\t-\tfile\twith\nnewline\0";
        assert!(local_comparison_path(names, None).is_err());
        assert!(local_comparison_path(names, Some("new\nname")).is_err());
        let path = "file\twith\nnewline";
        assert_eq!(local_comparison_path(names, Some(path)).unwrap(), path);
        assert!(local_comparison_path(names, Some("absent")).is_err());
        assert!(local_comparison_path("1\t2\t\0old\0", None).is_err());
    }

    #[tokio::test]
    async fn log_comparisons_do_not_refresh_the_index_even_for_stat_only_changes() {
        use test_support::{commit_all, git, write};
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("log-compare-stat");
        write(&dir, "a.txt", "updated\n");
        write(&dir, "side", "other\n");
        write(&dir, "z.txt", "tracked\n");
        commit_all(&dir, "edited");
        git(&dir, &["config", "diff.autoRefreshIndex", "true"]);
        let tip = git(&dir, &["rev-parse", "HEAD"]);
        let state = test_state();
        let repo = state.repos.open(&dir).await.unwrap().unwrap();
        let root = repo.root().to_string_lossy().into_owned();
        let index = std::fs::read(dir.join(".git/index")).unwrap();
        // Keep bytes identical to the index while invalidating its cached stat metadata.
        for name in ["a.txt", "side"] {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(dir.join(name))
                .unwrap();
            file.set_modified(
                std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
            )
            .unwrap();
        }
        let args = json!({"root": root, "hashes": [tip.trim()]});
        let error = log_comparison_request(&state, "compareWithLocal", &args)
            .await
            .unwrap_err();
        assert_eq!(error.message, "No changes to compare");
        assert_eq!(
            std::fs::read(dir.join(".git/index")).unwrap(),
            index,
            "scan refreshed index"
        );
        let diff = state
            .log
            .get_diff(&root, "a.txt", tip.trim(), "WORKTREE", 3)
            .await
            .unwrap();
        assert!(diff.hunks.is_empty());
        assert_eq!(
            std::fs::read(dir.join(".git/index")).unwrap(),
            index,
            "viewer refreshed index"
        );
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"updated\n");
        assert_eq!(std::fs::read(dir.join("side")).unwrap(), b"other\n");
        // Stat-only neighbors sort first but must not steal the actual changed path.
        write(&dir, "z.txt", "only real change\n");
        let request = log_comparison_request(&state, "compareWithLocal", &args)
            .await
            .unwrap();
        assert_eq!(request.path, "z.txt");
        let mut explicit = args;
        explicit["path"] = json!("a.txt");
        assert!(
            log_comparison_request(&state, "compareWithLocal", &explicit)
                .await
                .is_err()
        );
        explicit["path"] = json!("z.txt");
        assert_eq!(
            log_comparison_request(&state, "compareWithLocal", &explicit)
                .await
                .unwrap(),
            request
        );
        assert_eq!(std::fs::read(dir.join(".git/index")).unwrap(), index);
    }

    #[tokio::test]
    async fn log_comparisons_refuse_unchanged_ranges_renames_and_shallow_roots() {
        use test_support::git;
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("log-compare-boundary");
        let initial = git(&dir, &["rev-parse", "HEAD"]);
        git(&dir, &["mv", "a.txt", "renamed.txt"]);
        test_support::commit_all(&dir, "rename");
        let tip = git(&dir, &["rev-parse", "HEAD"]);
        let state = test_state();
        let repo = state.repos.open(&dir).await.unwrap().unwrap();
        let args = json!({"root": repo.root(), "hashes": [tip.trim()]});
        let unchanged = log_comparison_request(&state, "compareWithLocal", &args)
            .await
            .unwrap_err();
        assert_eq!(unchanged.message, "No changes to compare");
        let pair = json!({"root": repo.root(), "hashes": [tip.trim(), initial.trim()]});
        let renamed = log_comparison_request(&state, "compareVersions", &pair)
            .await
            .unwrap_err();
        assert!(renamed.message.contains("renamed"), "{renamed:?}");
        let local = json!({"root": repo.root(), "hashes": [initial.trim()]});
        let renamed = log_comparison_request(&state, "compareWithLocal", &local)
            .await
            .unwrap_err();
        assert!(renamed.message.contains("renamed"), "{renamed:?}");
        std::fs::write(dir.join(".git/shallow"), &tip).unwrap();
        let shallow = log_comparison_request(&state, "showDiff", &args)
            .await
            .unwrap_err();
        assert!(
            shallow.message.contains("parent is unavailable"),
            "{shallow:?}"
        );
    }

    #[tokio::test]
    async fn changed_file_versions_and_history_are_bound_to_the_requested_file_and_cutoff() {
        use test_support::{commit_all, git, write, Cleanup};
        let mut cleanup = Cleanup::new();
        let parent = cleanup.dir("log-file-version");
        let file = "z/file[1].txt";
        let adjacent = "z/file1.txt";
        let first = "a/first.txt";
        let state = test_state();
        let mut roots = vec![];
        let snapshot = |dir: &Path| {
            (
                git(dir, &["show-ref", "--head"]),
                std::fs::read(dir.join(".git/index")).unwrap(),
                [first, adjacent, file].map(|p| std::fs::read(dir.join(p)).unwrap()),
            )
        };
        for id in ["A", "B"] {
            let dir = parent.join(id).join("project");
            std::fs::create_dir_all(&dir).unwrap();
            git(&dir, &["init", "--initial-branch=main", "--template="]);
            write(&dir, file, &format!("{id} base\n"));
            commit_all(&dir, "base");
            write(&dir, adjacent, "literal path neighbor\n");
            commit_all(&dir, "neighbor only");
            write(&dir, first, "not selected\n");
            write(&dir, file, &format!("{id} selected\n"));
            commit_all(&dir, "inclusive cutoff");
            write(&dir, file, &format!("{id} newer\n"));
            commit_all(&dir, "above cutoff");
            write(&dir, file, &format!("{id} index\n"));
            git(&dir, &["--literal-pathspecs", "add", "--", file]);
            write(&dir, file, &format!("{id} working\n"));
            let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
            crate::handlers::app::open_repo(&state, &root)
                .await
                .unwrap();
            roots.push((root, snapshot(&dir)));
        }
        let a = &roots[0].0;
        let b = &roots[1].0;
        crate::handlers::app::set_active_repo(&state, a).unwrap();
        let cutoff = git(Path::new(b), &["rev-parse", "HEAD^"]).trim().to_owned();
        let files = load_commit_changes(&state.executor, b, std::slice::from_ref(&cutoff))
            .await
            .unwrap();
        assert_eq!(files[0].path, first);
        let selected = &files[1..];
        assert_eq!(selected[0].path, file);
        for id in ["openRepositoryVersion", "get"] {
            let args = json!({"id": id, "root": b, "right": cutoff});
            let req = changed_file_request(&state, &args, selected).await.unwrap();
            assert_eq!(req.repo_root, *b);
            assert_eq!(req.path, file);
            assert_eq!(req.before.as_deref(), Some(rebased_core::log::EMPTY_TREE));
            assert_eq!(req.after.as_deref(), Some(cutoff.as_str()));
            let diff = state
                .log
                .get_diff(
                    b,
                    file,
                    req.before.as_ref().unwrap(),
                    req.after.as_ref().unwrap(),
                    3,
                )
                .await
                .unwrap();
            let contents = serde_json::to_value(diff).unwrap();
            assert_eq!(
                contents["hunks"][0]["lines"],
                json!([{"t":"+","s":"B selected"}])
            );
            assert!(changed_file_request(&state, &args, &files).await.is_err());
            let bad = json!({"id": id, "root": a, "right": cutoff});
            assert!(changed_file_request(&state, &bad, selected).await.is_err());
            for bad_path in ["a", "missing.txt", "../other"] {
                let invalid_file = change_at(b, bad_path, rebased_types::ChangeStatus::Modified);
                assert!(changed_file_request(&state, &args, &[invalid_file])
                    .await
                    .is_err());
            }
        }
        let init = open_tab(&state, json!({
            "mode":"history", "repoRoots":[b], "multi":false,
            "filters":{"branches":[cutoff],"paths":[file],"users":[],"text":"","regex":false,"matchCase":false}
        })).await.unwrap();
        assert_eq!(init["root"], *b);
        assert_eq!(init["mode"], "history");
        assert_eq!(init["filters"]["branches"], json!([cutoff]));
        let id = init["tabId"].as_str().unwrap();
        let rows = tab_call(&state, id, "rows", json!({"start":0, "count":10}))
            .await
            .unwrap();
        assert_eq!(rows["rows"][0]["h"], cutoff);
        let titles = rows["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["s"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(titles, ["inclusive cutoff", "base"]);
        state.log.close_tab(id).await;
        for (root, before) in roots {
            assert_eq!(snapshot(Path::new(&root)), before);
        }
    }

    #[tokio::test]
    async fn selected_changed_file_and_typed_refs_use_their_own_worktree_and_snapshot() {
        if !test_support::isolated("handlers::log::tests::selected_changed_file_and_typed_refs_use_their_own_worktree_and_snapshot") {
            return;
        }
        use rebased_types::branches::BranchRefKind;
        let mut cleanup = test_support::Cleanup::new();
        let parent = cleanup.dir("log-read-scope");
        let path = "z/selected.txt";
        let neighbor = "a/neighbor.txt";
        let mut repos = Vec::new();
        let state = test_state();
        for identity in ["A", "B"] {
            let dir = parent.join(identity).join("project");
            std::fs::create_dir_all(&dir).unwrap();
            test_support::git(&dir, &["init", "--initial-branch=main", "--template="]);
            test_support::write(&dir, "0/stat.txt", "same bytes\n");
            test_support::write(&dir, "1/original.txt", &format!("{identity} stable\n"));
            for label in ["PARENT", "BRANCH", "TAG", "HEAD"] {
                test_support::write(&dir, path, &format!("{identity}-{label}\n"));
                test_support::write(&dir, neighbor, &format!("{identity}-NEIGHBOR-{label}\n"));
                test_support::commit_all(&dir, &format!("{identity}-{label}"));
                if label == "BRANCH" {
                    test_support::git(&dir, &["branch", "shared"]);
                }
                if label == "TAG" {
                    test_support::git(&dir, &["tag", "-a", "-m", "annotated", "shared"]);
                }
            }
            test_support::write(&dir, path, &format!("{identity}-INDEX\n"));
            test_support::git(&dir, &["add", "--", path]);
            test_support::write(&dir, path, &format!("{identity}-WORKTREE\n"));
            let index = std::fs::read(dir.join(".git/index")).unwrap();
            let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
            crate::handlers::app::open_repo(&state, &root)
                .await
                .unwrap();
            let stat = std::fs::OpenOptions::new()
                .write(true)
                .open(dir.join("0/stat.txt"))
                .unwrap();
            stat.set_modified(
                std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
            )
            .unwrap();
            repos.push((root, dir, index));
        }
        let (root_a, a, _) = &repos[0];
        let (root_b, b, _) = &repos[1];
        crate::handlers::app::set_active_repo(&state, root_a).unwrap();
        let branch = test_support::git(b, &["rev-parse", "refs/heads/shared"])
            .trim()
            .to_string();
        let tag = test_support::git(b, &["rev-parse", "refs/tags/shared^{commit}"])
            .trim()
            .to_string();
        let ambiguous = test_support::git(b, &["show", "shared:z/selected.txt"]);
        assert!(ambiguous.contains("B-TAG"), "{ambiguous}");
        let head = test_support::git(b, &["rev-parse", "HEAD"])
            .trim()
            .to_owned();
        let all_refs = test_support::git(b, &["show-ref", "--head"]);
        for (kind, oid, label) in [("local", &branch, "BRANCH"), ("tag", &tag, "TAG")] {
            let args = json!({"root":root_b,"type":kind,"name":"shared","currentBranch":"main",
                "expectedHead":head,"expectedHash":oid});
            let req = ref_current_comparison(&state, &args)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                (
                    req.repo_root.as_str(),
                    req.path.as_str(),
                    req.before.as_deref(),
                    req.after.as_deref()
                ),
                (
                    root_b.as_str(),
                    neighbor,
                    Some(head.as_str()),
                    Some(oid.as_str())
                )
            );
            let diff = state
                .log
                .get_diff(root_b, neighbor, &head, oid, 0)
                .await
                .unwrap();
            let diff = serde_json::to_string(&diff).unwrap();
            assert!(
                diff.contains("B-NEIGHBOR-HEAD") && diff.contains(&format!("B-NEIGHBOR-{label}")),
                "{diff}"
            );
            assert!(
                !diff.contains("A-NEIGHBOR")
                    && !diff.contains("WORKTREE")
                    && !diff.contains("INDEX")
            );
            for (field, value) in [
                ("root", json!(root_a)),
                ("root", Value::Null),
                ("expectedHead", json!(branch)),
                ("expectedHash", json!(head)),
                ("currentBranch", json!("different")),
                ("type", json!("unexpected")),
            ] {
                let mut stale = args.clone();
                stale[field] = value;
                assert!(
                    ref_current_comparison(&state, &stale).await.is_err(),
                    "{stale}"
                );
            }
        }
        assert_eq!(test_support::git(b, &["show-ref", "--head"]), all_refs);
        assert_eq!(std::fs::read(b.join(".git/index")).unwrap(), repos[1].2);
        let files = load_commit_changes(&state.executor, root_b, &[tag.clone()])
            .await
            .unwrap();
        let selected = files.into_iter().find(|file| file.path == path).unwrap();
        let args = json!({ "id": "compareWithLocal", "root": root_b, "right": tag });
        let request = changed_file_request(&state, &args, std::slice::from_ref(&selected))
            .await
            .unwrap();
        for (request, file, left, right) in [
            (request, path, tag.as_str(), "B-TAG"),
            (
                ref_worktree_request(&state, root_b, "shared", BranchRefKind::Local, Some(path))
                    .await
                    .unwrap()
                    .unwrap(),
                path,
                branch.as_str(),
                "B-BRANCH",
            ),
            (
                ref_worktree_request(&state, root_b, "shared", BranchRefKind::Local, None)
                    .await
                    .unwrap()
                    .unwrap(),
                neighbor,
                branch.as_str(),
                "B-NEIGHBOR-BRANCH",
            ),
            (
                ref_worktree_request(&state, root_b, "shared", BranchRefKind::Tag, None)
                    .await
                    .unwrap()
                    .unwrap(),
                neighbor,
                tag.as_str(),
                "B-NEIGHBOR-TAG",
            ),
        ] {
            assert_eq!(
                (
                    request.repo_root.as_str(),
                    request.path.as_str(),
                    request.before.as_deref(),
                    request.after.as_deref()
                ),
                (root_b.as_str(), file, Some(left), Some("WORKTREE"))
            );
            let diff = state
                .log
                .get_diff(root_b, file, left, "WORKTREE", 0)
                .await
                .unwrap();
            let diff = serde_json::to_string(&diff).unwrap();
            let live = if file == path {
                "B-WORKTREE"
            } else {
                "B-NEIGHBOR-HEAD"
            };
            assert!(diff.contains(right) && diff.contains(live), "{diff}");
            assert!(
                !diff.contains("INDEX") && !diff.contains("A-WORKTREE"),
                "{diff}"
            );
        }
        for bad in [
            json!({"right": tag}),
            json!({"root": root_a,"right": tag}),
            json!({"root":root_b,"right":"HEAD"}),
            json!({"root":root_b,"right":test_support::git(a,&["rev-parse","HEAD"]).trim()}),
        ] {
            assert!(
                changed_file_request(&state, &bad, std::slice::from_ref(&selected))
                    .await
                    .is_err(),
                "{bad}"
            );
        }
        assert!(
            ref_worktree_request(&state, root_b, "shared~1", BranchRefKind::Local, None)
                .await
                .is_err()
        );
        // A standalone diff reads one path on both sides. A pure rename must
        // not be shown as a full addition under the new name.
        assert_eq!(std::fs::read(b.join(".git/index")).unwrap(), repos[1].2);
        let refs = test_support::git(b, &["show-ref", "--head"]);
        let moved = "1/new name.txt";
        test_support::git(b, &["mv", "--", "1/original.txt", moved]);
        let renamed_index = std::fs::read(b.join(".git/index")).unwrap();
        for kind in [BranchRefKind::Local, BranchRefKind::Tag] {
            for requested in [None, Some(moved)] {
                let err = ref_worktree_request(&state, root_b, "shared", kind, requested)
                    .await
                    .unwrap_err();
                assert!(err.message.contains("renamed"), "{err:?}");
            }
        }
        assert_eq!(test_support::git(b, &["show-ref", "--head"]), refs);
        assert_eq!(std::fs::read(b.join(moved)).unwrap(), b"B stable\n");
        assert!(!b.join("1/original.txt").exists());
        assert_eq!(
            std::fs::read(a.join("1/original.txt")).unwrap(),
            b"A stable\n"
        );
        assert!(!a.join(moved).exists());
        for (i, (_, dir, index)) in repos.into_iter().enumerate() {
            let expected_index = if i == 0 { &index } else { &renamed_index };
            assert_eq!(
                &std::fs::read(dir.join(".git/index")).unwrap(),
                expected_index
            );
            let identity = if i == 0 { "A" } else { "B" };
            assert_eq!(
                std::fs::read_to_string(dir.join(path)).unwrap(),
                format!("{identity}-WORKTREE\n")
            );
            assert_eq!(
                test_support::git(&dir, &["log", "-1", "--format=%s"]).trim(),
                format!("{identity}-HEAD")
            );
        }
    }

    #[tokio::test]
    async fn compare_before_local_diff_uses_selected_parent_and_live_worktree_only() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("compare-before");
        let selected = "z/selected.txt";
        let neighbor = "a/neighbor.txt";
        for label in ["HISTORIC-PARENT", "HISTORIC-SELECTED", "CURRENT-HEAD"] {
            test_support::write(&dir, selected, &format!("{label}\n"));
            test_support::write(&dir, neighbor, &format!("NEIGHBOR-{label}\n"));
            test_support::commit_all(&dir, label);
        }
        let parent = test_support::git(&dir, &["rev-parse", "HEAD~2"]);
        let older = test_support::git(&dir, &["rev-parse", "HEAD~1"]);
        let tip = test_support::git(&dir, &["rev-parse", "HEAD"]);
        test_support::write(&dir, selected, "CURRENT-INDEX\n");
        test_support::git(&dir, &["add", "--", selected]);
        test_support::write(&dir, selected, "CURRENT-WORKTREE\n");
        test_support::write(&dir, neighbor, "NEIGHBOR-WORKTREE\n");
        let index = std::fs::read(dir.join(".git/index")).unwrap();
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let other = cleanup.repo("compare-before-active");
        test_support::write(&other, selected, "UNRELATED-ACTIVE-REPO\n");
        test_support::commit_all(&other, "active repo");
        let other_tip = test_support::git(&other, &["rev-parse", "HEAD"]);
        let other_root = other.canonicalize().unwrap().to_string_lossy().into_owned();
        crate::handlers::app::open_repo(&state, &other_root)
            .await
            .unwrap();
        crate::handlers::app::set_active_repo(&state, &other_root).unwrap();
        let files = load_commit_changes(&state.executor, &root, &[older.trim().into()])
            .await
            .unwrap();
        let files = [files
            .into_iter()
            .find(|entry| entry.path == selected)
            .unwrap()];
        let args = json!({
            "root": root, "hashes": [older.trim()], "left": parent.trim(), "right": older.trim()
        });
        let request = compare_before_local_request(&state, &args, &files)
            .await
            .unwrap();
        let diff = state
            .log
            .get_diff(
                &request.repo_root,
                &request.path,
                request.before.as_deref().unwrap(),
                request.after.as_deref().unwrap(),
                3,
            )
            .await
            .unwrap();
        let lines: Vec<_> = diff
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .map(|line| line.s.as_str())
            .collect();
        assert_eq!(lines, ["HISTORIC-PARENT", "CURRENT-WORKTREE"]);
        assert_eq!(request.repo_root, root);
        assert_eq!(request.before.as_deref(), Some(parent.trim()));
        assert_eq!(request.after.as_deref(), Some("WORKTREE"));
        for bad in [
            json!({ "hashes": [older.trim()], "left": parent.trim(), "right": older.trim() }),
            json!({ "root": other_root, "hashes": [older.trim()], "left": parent.trim(), "right": older.trim() }),
            json!({ "root": root, "hashes": [older.trim()], "left": older.trim(), "right": older.trim() }),
            json!({ "root": root, "hashes": [older.trim(), tip.trim()], "left": parent.trim(), "right": older.trim() }),
        ] {
            assert!(compare_before_local_request(&state, &bad, &files)
                .await
                .is_err());
        }
        assert_eq!(test_support::git(&other, &["rev-parse", "HEAD"]), other_tip);
        assert_eq!(
            std::fs::read(other.join(selected)).unwrap(),
            b"UNRELATED-ACTIVE-REPO\n"
        );
        assert_eq!(test_support::git(&dir, &["rev-parse", "HEAD"]), tip);
        assert_eq!(std::fs::read(dir.join(".git/index")).unwrap(), index);
        assert_eq!(
            std::fs::read(dir.join(selected)).unwrap(),
            b"CURRENT-WORKTREE\n"
        );
        assert_eq!(
            std::fs::read(dir.join(neighbor)).unwrap(),
            b"NEIGHBOR-WORKTREE\n"
        );
    }

    #[tokio::test]
    async fn compare_before_local_refuses_rename_without_two_path_diff() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("compare-before-rename");
        let parent = test_support::git(&dir, &["rev-parse", "HEAD"]);
        test_support::git(&dir, &["mv", "a.txt", "renamed.txt"]);
        test_support::commit_all(&dir, "rename");
        let hash = test_support::git(&dir, &["rev-parse", "HEAD"]);
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let client = change_at(&root, "renamed.txt", rebased_types::ChangeStatus::Modified);
        let args = json!({
            "root": root, "hashes": [hash.trim()], "left": parent.trim(), "right": hash.trim(),
        });
        let error = compare_before_local_request(&state, &args, &[client])
            .await
            .unwrap_err();
        assert!(error.message.contains("renamed or copied"), "{error:?}");
        assert_eq!(std::fs::read(dir.join("renamed.txt")).unwrap(), b"hello\n");
        assert_eq!(test_support::git(&dir, &["rev-parse", "HEAD"]), hash);
    }

    #[tokio::test]
    async fn patch_exports_bind_exact_log_commits_and_local_changes_without_clipboard() {
        let mut cleanup = test_support::Cleanup::new();
        let a = cleanup.repo("logpatch-active-a");
        let b = cleanup.repo("logpatch-target-b");
        let mut selections = Vec::new();
        let state = test_state();
        for (repo, role) in [(&a, "A"), (&b, "B")] {
            for file in [
                "old.txt",
                "middle.txt",
                "new.txt",
                "local-target.txt",
                "local-neighbor.txt",
            ] {
                test_support::write(repo, file, &format!("{role} OLD {file}\n"));
            }
            test_support::commit_all(repo, &format!("{role} before"));
            let mut hashes = Vec::new();
            for file in ["old.txt", "middle.txt", "new.txt"] {
                test_support::write(repo, file, &format!("{role} COMMIT {file}\n"));
                test_support::commit_all(repo, file);
                hashes.push(
                    test_support::git(repo, &["rev-parse", "HEAD"])
                        .trim()
                        .to_string(),
                );
            }
            test_support::write(
                repo,
                "local-neighbor.txt",
                &format!("{role} INDEX neighbor\n"),
            );
            test_support::git(repo, &["add", "--", "local-neighbor.txt"]);
            test_support::write(
                repo,
                "local-neighbor.txt",
                &format!("{role} WORKTREE neighbor\n"),
            );
            test_support::write(
                repo,
                "local-target.txt",
                &format!("{role} WORKTREE target\n"),
            );
            let root = repo.canonicalize().unwrap().to_string_lossy().into_owned();
            crate::handlers::app::open_repo(&state, &root)
                .await
                .unwrap();
            selections.push((
                root,
                hashes,
                std::fs::read(repo.join(".git/index")).unwrap(),
            ));
        }
        let (a_root, a_hashes, a_index) = &selections[0];
        let (b_root, b_hashes, b_index) = &selections[1];
        crate::handlers::app::set_active_repo(&state, a_root).unwrap();
        let skipped = [b_hashes[2].clone(), b_hashes[0].clone()];
        let baseline = state
            .commit
            .lock()
            .await
            .create_patch_from_commits(b_root, &skipped, None, false)
            .await
            .unwrap();
        assert!(
            baseline.patch.contains("+B COMMIT middle.txt"),
            "old exporter includes the omitted middle commit"
        );
        let error = commit_log_patch(&state, &json!({"root":b_root, "hashes":skipped}))
            .await
            .unwrap_err();
        assert!(error.message.contains("consecutive commits"), "{error:?}");
        let patch = commit_log_patch(
            &state,
            &json!({"root":b_root, "hashes":[b_hashes[2], b_hashes[1]]}),
        )
        .await
        .unwrap();
        assert!(
            patch.contains("+B COMMIT middle.txt") && patch.contains("+B COMMIT new.txt"),
            "{patch}"
        );
        assert!(
            !patch.contains("old.txt") && !patch.contains("local-") && !patch.contains("A COMMIT"),
            "{patch}"
        );
        let single = commit_log_patch(&state, &json!({"root":b_root, "hashes":[b_hashes[0]]}))
            .await
            .unwrap();
        assert!(
            single.contains("+B COMMIT old.txt") && !single.contains("middle.txt"),
            "{single}"
        );
        for bad in [
            json!({"hashes":[b_hashes[0]]}),
            json!({"root":a_root,"hashes":[b_hashes[0]]}),
            json!({"root":b_root,"hashes":[b_hashes[0], a_hashes[0]]}),
            json!({"root":b_root,"hashes":[b_hashes[0], b_hashes[0]]}),
            json!({"root":b_root,"hashes":["HEAD"]}),
        ] {
            assert!(commit_log_patch(&state, &bad).await.is_err(), "{bad}");
        }
        let local = state
            .commit
            .lock()
            .await
            .create_patch(
                &[rebased_core::commit::change_key(b_root, "local-target.txt")],
                false,
                None,
            )
            .await
            .unwrap();
        assert!(
            local.contains("-B OLD local-target.txt") && local.contains("+B WORKTREE target"),
            "{local}"
        );
        assert!(
            !local.contains("local-neighbor.txt") && !local.contains("A WORKTREE"),
            "{local}"
        );
        for (repo, hashes, index, role) in
            [(&a, a_hashes, a_index, "A"), (&b, b_hashes, b_index, "B")]
        {
            assert_eq!(
                test_support::git(repo, &["rev-parse", "HEAD"]).trim(),
                hashes[2]
            );
            assert_eq!(&std::fs::read(repo.join(".git/index")).unwrap(), index);
            assert_eq!(
                std::fs::read_to_string(repo.join("local-target.txt")).unwrap(),
                format!("{role} WORKTREE target\n")
            );
            assert_eq!(
                std::fs::read_to_string(repo.join("local-neighbor.txt")).unwrap(),
                format!("{role} WORKTREE neighbor\n")
            );
        }
    }

    #[tokio::test]
    async fn single_merge_log_patch_uses_its_first_parent() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("log-patch-merge-parent");
        test_support::write(&dir, "base", "base\n");
        test_support::commit_all(&dir, "base");
        let branch = test_support::git(&dir, &["branch", "--show-current"]);
        test_support::git(&dir, &["checkout", "-b", "side"]);
        test_support::write(&dir, "side", "selected merge contribution\n");
        test_support::commit_all(&dir, "side change");
        let side = test_support::git(&dir, &["rev-parse", "HEAD"]);
        test_support::git(&dir, &["checkout", branch.trim()]);
        test_support::write(&dir, "main-only", "already in first parent\n");
        test_support::commit_all(&dir, "first-parent change");
        test_support::git(&dir, &["merge", "--no-ff", "-m", "merge side", "side"]);
        let head = test_support::git(&dir, &["rev-parse", "HEAD"]);
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let before = std::fs::read(dir.join(".git/index")).unwrap();
        let patch = commit_log_patch(&state, &json!({"root":root,"hashes":[head.trim()]}))
            .await
            .unwrap();
        assert!(
            patch.contains("+selected merge contribution") && !patch.contains("main-only"),
            "{patch}"
        );
        let err = commit_log_patch(
            &state,
            &json!({"root":root,"hashes":[head.trim(),side.trim()]}),
        )
        .await
        .unwrap_err();
        assert!(err.message.contains("by itself"));
        assert_eq!(std::fs::read(dir.join(".git/index")).unwrap(), before);
        assert_eq!(test_support::git(&dir, &["rev-parse", "HEAD"]), head);
    }

    #[tokio::test]
    async fn changed_files_patch_uses_historic_parent_and_selected_paths() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("historical-patch");
        let selected = "historical[1].txt";
        let neighbor = "historical1.txt";
        for label in ["historical-parent", "historical-selected", "current-head"] {
            test_support::write(&dir, selected, &format!("selected-{label}\n"));
            test_support::write(&dir, neighbor, &format!("neighbor-{label}\n"));
            test_support::commit_all(&dir, label);
        }
        let parent = test_support::git(&dir, &["rev-parse", "HEAD~2"]);
        let hash = test_support::git(&dir, &["rev-parse", "HEAD~1"]);
        let head = test_support::git(&dir, &["rev-parse", "HEAD"]);
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let other = cleanup.repo("historical-patch-other-active");
        let other_root = other.canonicalize().unwrap().to_string_lossy().into_owned();
        crate::handlers::app::open_repo(&state, &other_root)
            .await
            .unwrap();
        crate::handlers::app::set_active_repo(&state, &other_root).unwrap();
        let changes = load_commit_changes(&state.executor, &root, &[hash.trim().into()])
            .await
            .unwrap();
        let changes = [changes
            .into_iter()
            .find(|change| change.path == selected)
            .unwrap()];
        let args = json!({ "left": parent.trim(), "right": hash.trim(), "hashes": [hash.trim()] });
        let clean_patch = changed_files_patch(&state, &args, &changes).await.unwrap();

        for path in [selected, neighbor] {
            test_support::write(&dir, path, "CURRENT INDEX CONTENT\n");
        }
        test_support::git(&dir, &["add", "--", selected, neighbor]);
        for path in [selected, neighbor] {
            test_support::write(&dir, path, "CURRENT WORKTREE CONTENT\n");
        }
        let index = std::fs::read(dir.join(".git/index")).unwrap();
        let dirty_patch = changed_files_patch(&state, &args, &changes).await.unwrap();
        assert!(
            dirty_patch.contains("-selected-historical-parent\n"),
            "{dirty_patch}"
        );
        assert!(
            dirty_patch.contains("+selected-historical-selected\n"),
            "{dirty_patch}"
        );
        assert!(!dirty_patch.contains(neighbor), "{dirty_patch}");
        assert!(!dirty_patch.contains("CURRENT "), "{dirty_patch}");
        assert_eq!(clean_patch, dirty_patch);
        // A different, active repository cannot win over selected change metadata.
        assert!(changed_files_patch(&state, &json!({
            "root": other_root, "left": parent.trim(), "right": hash.trim(), "hashes": [hash.trim()],
        }), &changes).await.is_err());
        for invalid in [
            json!({ "left": "WORKTREE", "right": hash.trim(), "hashes": [hash.trim()] }),
            json!({ "left": parent.trim(), "right": "HEAD", "hashes": [hash.trim()] }),
            json!({ "left": parent.trim(), "right": hash.trim(), "hashes": [hash.trim(), head.trim()] }),
        ] {
            assert!(changed_files_patch(&state, &invalid, &changes)
                .await
                .is_err());
        }
        let mut missing = changes[0].clone();
        missing.path = "missing.txt".into();
        assert!(changed_files_patch(&state, &args, &[missing])
            .await
            .is_err());

        let history = open_tab(
            &state,
            json!({
                "mode": "history", "repoRoot": root, "paths": [selected]
            }),
        )
        .await
        .unwrap();
        let tab = state.log.tab(history["tabId"].as_str().unwrap()).unwrap();
        assert_eq!(
            file_history_patch(&state, &tab, &json!({ "hashes": [hash.trim()] }))
                .await
                .unwrap(),
            clean_patch
        );
        assert!(file_history_patch(
            &state,
            &tab,
            &json!({ "root": other_root, "hashes": [hash.trim()] })
        )
        .await
        .is_err());
        let unscoped = state
            .commit
            .lock()
            .await
            .create_patch_from_commits(&root, &[hash.trim().into()], None, false)
            .await
            .unwrap()
            .patch;
        assert!(
            unscoped.contains(neighbor),
            "old File History requested the whole commit"
        );
        assert!(
            unscoped.contains("+neighbor-historical-selected"),
            "{unscoped}"
        );
        assert_eq!(test_support::git(&dir, &["rev-parse", "HEAD"]), head);
        assert_eq!(std::fs::read(dir.join(".git/index")).unwrap(), index);
        for path in [selected, neighbor] {
            assert_eq!(
                std::fs::read(dir.join(path)).unwrap(),
                b"CURRENT WORKTREE CONTENT\n"
            );
        }
    }

    #[tokio::test]
    async fn historical_patch_distinguishes_initial_commit_from_shallow_boundary() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("initial-patch");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let initial = test_support::git(&dir, &["rev-parse", "HEAD"]);
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let changes = [change_at(
            &root,
            "a.txt",
            rebased_types::ChangeStatus::Added,
        )];
        let patch = changed_files_patch(&state, &json!({
            "left": rebased_core::log::EMPTY_TREE, "right": initial.trim(), "hashes": [initial.trim()],
        }), &changes).await.unwrap();
        assert!(patch.contains("new file mode "), "{patch}");
        assert!(patch.contains("+hello\n"), "{patch}");

        test_support::write(&dir, "a.txt", "second\n");
        test_support::commit_all(&dir, "commit with parent");
        let newer = test_support::git(&dir, &["rev-parse", "HEAD"]);
        // Real shallow clones mark boundary commits in .git/shallow. A local
        // fixture can mark the same boundary without any remote or transport.
        std::fs::write(dir.join(".git/shallow"), &newer).unwrap();
        let error = changed_files_patch(&state, &json!({
            "left": rebased_core::log::EMPTY_TREE, "right": newer.trim(), "hashes": [newer.trim()],
        }), &changes).await.unwrap_err();
        assert!(error.message.contains("parent is unavailable"), "{error:?}");
    }

    #[tokio::test]
    async fn history_annotation_uses_bound_file_and_revision_despite_active_repository() {
        let mut cleanup = test_support::Cleanup::new();
        let a = cleanup.repo("annotation-a");
        let b = cleanup.repo("annotation-b");
        for (dir, side) in [(&a, "A"), (&b, "B")] {
            for version in ["historical", "head"] {
                test_support::write(dir, "a/same.txt", &format!("{side} neighbor {version}\n"));
                test_support::write(dir, "z/same.txt", &format!("{side} target {version}\n"));
                test_support::commit_all(dir, &format!("{side} {version}"));
            }
            test_support::write(dir, "z/same.txt", &format!("{side} worktree\n"));
        }
        let a_root = a.canonicalize().unwrap().to_string_lossy().into_owned();
        let b_root = b.canonicalize().unwrap().to_string_lossy().into_owned();
        let hash = test_support::git(&b, &["rev-parse", "HEAD^"])
            .trim()
            .to_string();
        let a_hash = test_support::git(&a, &["rev-parse", "HEAD^"])
            .trim()
            .to_string();
        let state = test_state();
        for root in [&b_root, &a_root] {
            crate::handlers::app::open_repo(&state, root).await.unwrap();
        }
        crate::handlers::app::set_active_repo(&state, &a_root).unwrap();
        let tab = open_tab(
            &state,
            json!({"mode":"history","repoRoot":b_root,"paths":["z/same.txt"]}),
        )
        .await
        .unwrap();
        let id = tab["tabId"].as_str().unwrap();
        let baseline =
            resolve_action_path(&state, &b_root, &json!({}), std::slice::from_ref(&hash))
                .await
                .unwrap();
        assert_eq!(baseline, "a/same.txt");
        let request = history_annotation_request(
            &state,
            id,
            &json!({"root":b_root,"path":"z/same.txt","hashes":[hash]}),
        )
        .await
        .unwrap();
        assert_eq!(request.mode, "blame");
        assert_eq!(request.repo_root, b_root);
        assert_eq!(request.path, "z/same.txt");
        assert_eq!(request.revision.as_deref(), Some(hash.as_str()));
        let content = state
            .log
            .file_content(
                &request.repo_root,
                &request.path,
                request.revision.as_deref(),
            )
            .await
            .unwrap();
        assert_eq!(content, "B target historical\n");
        for bad in [
            json!({"hashes":[hash]}),
            json!({"root":a_root,"path":"z/same.txt","hashes":[hash]}),
            json!({"root":b_root,"path":"a/same.txt","hashes":[hash]}),
            json!({"root":b_root,"path":"z/same.txt","hashes":[a_hash]}),
            json!({"root":b_root,"path":"z/same.txt","hashes":["HEAD"]}),
            json!({"root":b_root,"path":"z/same.txt","hashes":[hash, a_hash]}),
        ] {
            assert!(
                history_annotation_request(&state, id, &bad).await.is_err(),
                "{bad}"
            );
        }
        let mut filters = empty_filters();
        filters.paths = vec!["a/same.txt".into()];
        state
            .log
            .tab(id)
            .unwrap()
            .set_filters(filters)
            .await
            .unwrap();
        assert!(history_annotation_request(
            &state,
            id,
            &json!({"root":b_root,"path":"z/same.txt","hashes":[hash]})
        )
        .await
        .is_err());
        assert_eq!(
            std::fs::read(b.join("z/same.txt")).unwrap(),
            b"B worktree\n"
        );
    }

    #[tokio::test]
    async fn history_get_restores_only_the_bound_clean_file() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("history-get");
        let without_file = test_support::git(&dir, &["rev-parse", "HEAD"]);
        test_support::write(&dir, "a.txt", "neighbor historical\n");
        test_support::write(&dir, "z-history.txt", "file historical\n");
        test_support::commit_all(&dir, "history snapshot");
        let hash = test_support::git(&dir, &["rev-parse", "HEAD"]);
        test_support::write(&dir, "a.txt", "neighbor current\n");
        test_support::write(&dir, "z-history.txt", "file current\n");
        test_support::commit_all(&dir, "current");
        let head = test_support::git(&dir, &["rev-parse", "HEAD"]);
        let index = std::fs::read(dir.join(".git/index")).unwrap();
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let history = open_tab(
            &state,
            json!({
                "mode": "history", "repoRoot": root, "paths": ["z-history.txt"]
            }),
        )
        .await
        .unwrap();
        let id = history["tabId"].as_str().unwrap();
        let other = cleanup.repo("history-get-other-active");
        let other_root = other.canonicalize().unwrap().to_string_lossy().into_owned();
        crate::handlers::app::open_repo(&state, &other_root)
            .await
            .unwrap();
        crate::handlers::app::set_active_repo(&state, &other_root).unwrap();
        let hash = hash.trim();
        let args = json!({ "hashes": [hash] });
        let no_blob = history_get(&state, id, &json!({ "hashes": [without_file.trim()] }))
            .await
            .unwrap_err();
        assert!(no_blob.message.contains("file does not exist"));
        assert_eq!(
            std::fs::read(dir.join("z-history.txt")).unwrap(),
            b"file current\n"
        );
        history_get(&state, id, &args).await.unwrap();

        let read = |name| std::fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(read("a.txt"), "neighbor current\n");
        assert_eq!(std::fs::read(other.join("a.txt")).unwrap(), b"hello\n");
        assert_eq!(read("z-history.txt"), "file historical\n");
        assert_eq!(test_support::git(&dir, &["rev-parse", "HEAD"]), head);
        assert_eq!(std::fs::read(dir.join(".git/index")).unwrap(), index);

        test_support::write(&dir, "z-history.txt", "unsaved externally\n");
        let err = history_get(&state, id, &args).await.unwrap_err();
        assert!(err.message.contains("No files restored"));
        assert_eq!(read("z-history.txt"), "unsaved externally\n");
        let non_history = open_tab(
            &state,
            json!({
                "mode": "log", "repoRoot": root, "paths": ["z-history.txt"]
            }),
        )
        .await
        .unwrap();
        let no_target = open_tab(
            &state,
            json!({
                "mode": "history", "repoRoot": root
            }),
        )
        .await
        .unwrap();
        let ambiguous = open_tab(
            &state,
            json!({ "mode": "history", "repoRoot": root, "paths": ["a.txt", "z-history.txt"] }),
        )
        .await
        .unwrap();
        for (tab, request) in [
            (ambiguous["tabId"].as_str().unwrap(), args.clone()),
            (non_history["tabId"].as_str().unwrap(), args.clone()),
            (no_target["tabId"].as_str().unwrap(), args.clone()),
            ("unknown-tab", args.clone()),
            (id, json!({ "hashes": [hash], "path": "a.txt" })),
            (id, json!({ "hashes": [hash], "root": other_root })),
            (id, json!({ "hashes": [hash, head] })),
        ] {
            assert!(history_get(&state, tab, &request).await.is_err());
        }
        let mut filters = empty_filters();
        filters.paths.push("a.txt".into());
        state
            .log
            .tab(id)
            .unwrap()
            .set_filters(filters)
            .await
            .unwrap();
        let err = history_get(&state, id, &args).await.unwrap_err();
        assert!(err.message.contains("original File History tab"));

        assert_eq!(read("a.txt"), "neighbor current\n");
        assert_eq!(read("z-history.txt"), "unsaved externally\n");
        assert_eq!(std::fs::read(dir.join(".git/index")).unwrap(), index);
    }

    /// `revertSelected` / `applySelected` restore worktree
    /// content only: the index and unrelated local edits stay untouched.
    #[tokio::test]
    async fn restore_paths_only_touches_the_worktree() {
        let dir = crate::handlers::test_support::init_repo("restore-paths");
        crate::handlers::test_support::write(&dir, "a.txt", "second\n");
        crate::handlers::test_support::write(&dir, "b.txt", "b\n");
        crate::handlers::test_support::commit_all(&dir, "second");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let log = crate::handlers::test_support::git(&dir, &["log", "--format=%H"]);
        let mut lines = log.lines();
        let head = lines.next().unwrap().to_string();
        let parent = lines.next().unwrap().to_string();
        let state = test_state();

        // Revert selected changes: a.txt goes back to the parent revision.
        restore_clean_paths_from(&state.executor, &root, &parent, &["a.txt".to_string()])
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "hello\n"
        );
        // b.txt keeps the commit's content, nothing was staged.
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "b\n");
        assert_eq!(
            crate::handlers::test_support::git(&dir, &["diff", "--cached", "--name-only"]),
            ""
        );

        // Restoring a different snapshot must not overwrite the local copy above.
        let error = restore_clean_paths_from(&state.executor, &root, &head, &["a.txt".to_string()])
            .await
            .unwrap_err();
        assert!(error.message.contains("No files restored"));
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "hello\n"
        );
        // A clean selected file can still be restored if other files are dirty.
        crate::handlers::test_support::write(&dir, "a.txt", "second\n");
        crate::handlers::test_support::write(&dir, "b.txt", "local\n");
        restore_clean_paths_from(&state.executor, &root, &head, &["a.txt".to_string()])
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("b.txt")).unwrap(),
            "local\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "second\n"
        );

        // Paths outside the repository are rejected.
        let error =
            restore_clean_paths_from(&state.executor, &root, &head, &["../escape".to_string()])
                .await
                .unwrap_err();
        assert_eq!(error.code, "invalid");
        // So are revisions that look like options.
        assert!(validate_revision_arg("-x").is_err());
    }

    #[tokio::test]
    async fn restore_paths_refuses_hidden_worktree_edits_without_clearing_index_flags() {
        let dir = crate::handlers::test_support::init_repo("restore-hidden-paths");
        let files = [
            ("a.txt", "--assume-unchanged", "h a.txt"),
            ("sparse.txt", "--skip-worktree", "S sparse.txt"),
        ];
        crate::handlers::test_support::write(&dir, "sparse.txt", "parent\n");
        crate::handlers::test_support::commit_all(&dir, "add sparse fixture");
        let parent = crate::handlers::test_support::git(&dir, &["rev-parse", "HEAD^{tree}"]);
        let parent = parent.trim();
        for (path, _, _) in files {
            crate::handlers::test_support::write(&dir, path, "head\n");
        }
        crate::handlers::test_support::commit_all(&dir, "update fixtures");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();

        for (path, flag, expected_index_tag) in files {
            crate::handlers::test_support::git(&dir, &["update-index", flag, "--", path]);
            crate::handlers::test_support::write(&dir, path, "local edit\n");
            if flag == "--assume-unchanged" {
                assert!(crate::handlers::test_support::git(
                    &dir,
                    &["status", "--porcelain=v1", "--", path],
                )
                .is_empty());
            }
            let paths = [path.to_string()];
            let before_confirm = ensure_restorable_paths(&state.executor, &root, parent, &paths)
                .await
                .unwrap_err();
            assert!(before_confirm.message.contains(path));
            let before_write = restore_clean_paths_from(&state.executor, &root, parent, &paths)
                .await
                .unwrap_err();
            assert_eq!(before_write.message, before_confirm.message);
            assert_eq!(
                std::fs::read_to_string(dir.join(path)).unwrap(),
                "local edit\n"
            );
            assert_eq!(
                crate::handlers::test_support::git(&dir, &["ls-files", "-v", "--", path]).trim(),
                expected_index_tag
            );
        }
    }

    #[tokio::test]
    async fn restore_paths_checks_persisted_flags_in_sparse_checkout() {
        let dir = crate::handlers::test_support::init_repo("restore-sparse-paths");
        crate::handlers::test_support::write(&dir, "sparse.txt", "parent\n");
        crate::handlers::test_support::commit_all(&dir, "add sparse path");
        let parent = crate::handlers::test_support::git(&dir, &["rev-parse", "HEAD^{tree}"]);
        crate::handlers::test_support::write(&dir, "sparse.txt", "head\n");
        crate::handlers::test_support::commit_all(&dir, "update sparse path");
        crate::handlers::test_support::git(
            &dir,
            &["sparse-checkout", "set", "--no-cone", "/a.txt"],
        );
        assert!(!dir.join("sparse.txt").exists());
        crate::handlers::test_support::write(&dir, "sparse.txt", "local edit\n");

        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        let error = restore_clean_paths_from(
            &state.executor,
            &root,
            parent.trim(),
            &["sparse.txt".to_string()],
        )
        .await
        .unwrap_err();
        assert!(error.message.contains("assume-unchanged or skip-worktree"));
        assert!(error.message.contains("sparse.txt"));
        assert_eq!(
            std::fs::read_to_string(dir.join("sparse.txt")).unwrap(),
            "local edit\n"
        );
        assert_eq!(
            crate::handlers::test_support::git(&dir, &["config", "core.sparseCheckout"]).trim(),
            "true"
        );
        assert_eq!(
            crate::handlers::test_support::git(
                &dir,
                &[
                    "-c",
                    "core.sparseCheckout=false",
                    "ls-files",
                    "-v",
                    "--",
                    "sparse.txt"
                ],
            )
            .trim(),
            "S sparse.txt"
        );
    }

    #[test]
    fn push_up_to_request_requires_a_pinned_commit_and_explicit_repo_branch() {
        let sha = "b".repeat(40);
        for request in [
            json!({ "branch": "main", "hashes": [sha] }),
            json!({ "root": "/fixture", "hashes": [sha] }),
            json!({ "root": "/fixture", "branch": "main", "hashes": ["HEAD"] }),
            json!({ "root": "/fixture", "branch": "main", "hashes": [sha, sha] }),
        ] {
            assert!(push_up_to_request(&request).is_err());
        }
        let request = json!({ "root": "/fixture", "branch": "main", "hashes": [sha] });
        assert_eq!(
            push_up_to_request(&request).unwrap(),
            ("/fixture".into(), "main".into(), sha)
        );
    }

    #[tokio::test]
    async fn push_up_to_confirms_only_selected_commit_and_configured_upstream() {
        use crate::handlers::test_support::{commit_all, git, write, Cleanup};
        let mut cleanup = Cleanup::new();
        let repo = cleanup.repo("push-up-to-local");
        let origin = cleanup.dir("push-up-to-wrong-default");
        let upstream = cleanup.dir("push-up-to-configured");
        git(&origin, &["init", "--bare", "-q"]);
        git(&upstream, &["init", "--bare", "-q"]);
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(
            &repo,
            &["remote", "add", "team/upstream", upstream.to_str().unwrap()],
        );
        write(&repo, "a.txt", "selected\n");
        commit_all(&repo, "select this commit");
        let selected = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        git(
            &repo,
            &["tag", "-a", "historical-tag", "-m", "must not be pushed"],
        );
        write(&repo, "a.txt", "after selection\n");
        commit_all(&repo, "must not be pushed");
        let newest = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        git(&repo, &["branch", "unrelated"]);
        git(&repo, &["config", "branch.main.remote", "team/upstream"]);
        git(
            &repo,
            &["config", "branch.main.merge", "refs/heads/release/v1"],
        );
        git(&repo, &["config", "remote.team/upstream.mirror", "true"]);
        git(&repo, &["config", "push.followTags", "true"]);
        git(&repo, &["config", "push.recurseSubmodules", "on-demand"]);
        git(&repo, &["config", "push.pushOption", "must-not-be-sent"]);
        let state = test_state();
        let plan = plan_push_up_to(&state.executor, &repo, "main", &selected)
            .await
            .unwrap();
        assert_eq!(plan.source, selected);
        assert_eq!(plan.remote, "team/upstream");
        assert_eq!(plan.target, "refs/heads/release/v1");
        let cancel = json!({ "button": "Cancel" });
        assert!(!finish_push_up_to(&state.executor, &repo, &plan, None)
            .await
            .unwrap());
        assert!(
            !finish_push_up_to(&state.executor, &repo, &plan, Some(&cancel))
                .await
                .unwrap()
        );
        assert!(git(&upstream, &["for-each-ref"]).is_empty());
        assert!(git(&origin, &["for-each-ref"]).is_empty());

        let confirm = json!({ "button": "Push" });
        assert!(
            finish_push_up_to(&state.executor, &repo, &plan, Some(&confirm))
                .await
                .unwrap()
        );
        let published = git(
            &upstream,
            &["for-each-ref", "--format=%(objectname) %(refname)"],
        );
        assert_eq!(
            published.trim(),
            format!("{selected} refs/heads/release/v1")
        );
        assert!(git(&origin, &["for-each-ref"]).is_empty());
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]).trim(), newest);
        assert_eq!(
            git(&repo, &["config", "remote.team/upstream.mirror"]).trim(),
            "true"
        );

        // A remote that moved ahead must reject the older snapshot without rewriting local or remote history.
        git(
            &repo,
            &[
                "-c",
                "push.pushOption=",
                "push",
                upstream.to_str().unwrap(),
                "HEAD:refs/heads/release/v1",
            ],
        );
        let error = finish_push_up_to(&state.executor, &repo, &plan, Some(&confirm))
            .await
            .unwrap_err();
        assert!(error.message.contains("No merge, rebase or force-push"));
        assert_eq!(
            git(&upstream, &["rev-parse", "refs/heads/release/v1"]).trim(),
            newest
        );
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]).trim(), newest);
    }

    #[tokio::test]
    async fn push_up_to_refuses_missing_ambiguous_or_changed_destination() {
        use crate::handlers::test_support::{git, Cleanup};
        let mut cleanup = Cleanup::new();
        let repo = cleanup.repo("push-up-to-missing");
        let canonical = cleanup.dir("push-up-to-canonical");
        let other = cleanup.dir("push-up-to-changed");
        git(&canonical, &["init", "--bare", "-q"]);
        git(&other, &["init", "--bare", "-q"]);
        git(
            &repo,
            &["remote", "add", "origin", canonical.to_str().unwrap()],
        );
        let selected = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        let state = test_state();
        assert!(plan_push_up_to(&state.executor, &repo, "main", &selected)
            .await
            .is_err());
        git(&repo, &["config", "branch.main.remote", "origin"]);
        git(
            &repo,
            &["config", "branch.main.merge", "refs/heads/release"],
        );
        assert!(
            plan_push_up_to(&state.executor, &repo, "wrong-branch", &selected)
                .await
                .is_err()
        );
        let plan = plan_push_up_to(&state.executor, &repo, "main", &selected)
            .await
            .unwrap();
        let confirm = json!({ "button": "Push" });

        git(
            &repo,
            &[
                "config",
                "--add",
                "remote.origin.pushurl",
                canonical.to_str().unwrap(),
            ],
        );
        git(
            &repo,
            &[
                "config",
                "--add",
                "remote.origin.pushurl",
                other.to_str().unwrap(),
            ],
        );
        assert!(plan_push_up_to(&state.executor, &repo, "main", &selected)
            .await
            .is_err());
        assert!(
            finish_push_up_to(&state.executor, &repo, &plan, Some(&confirm))
                .await
                .is_err()
        );
        git(&repo, &["config", "--unset-all", "remote.origin.pushurl"]);
        git(
            &repo,
            &["config", "remote.origin.pushurl", other.to_str().unwrap()],
        );
        let error = finish_push_up_to(&state.executor, &repo, &plan, Some(&confirm))
            .await
            .unwrap_err();
        assert!(error.message.contains("destination changed"));
        assert!(git(&canonical, &["for-each-ref"]).is_empty());
        assert!(git(&other, &["for-each-ref"]).is_empty());
    }

    #[tokio::test]
    async fn tracked_branch_prefills_the_upstream_when_a_tag_shares_its_name() {
        use test_support::{commit_all, git, write};
        if !test_support::isolated(
            "handlers::log::tests::tracked_branch_prefills_the_upstream_when_a_tag_shares_its_name",
        ) {
            return;
        }
        let mut cleanup = test_support::Cleanup::new();
        let a = cleanup.repo("track-a").canonicalize().unwrap();
        let b = cleanup.repo("track-b").canonicalize().unwrap();
        let state = test_state();
        for repo in [&a, &b] {
            let run = |args: &[&str]| git(repo, args);
            run(&["remote", "add", "origin", "/unused-fixture-origin"]);
            run(&["remote", "add", "team/review", "/unused-fixture-team"]);
            run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
            run(&["tag", "topic"]);
            write(repo, "a.txt", repo.to_str().unwrap());
            commit_all(repo, "other tip");
            run(&["branch", "topic"]);
            run(&["branch", "-u", "refs/remotes/origin/main", "topic"]);
            run(&["update-ref", "refs/remotes/team/review/release/v2", "HEAD"]);
            run(&["tag", "origin/main"]);
            run(&["tag", "team/review/release/v2", "HEAD^"]);
            write(repo, "a.txt", "staged");
            run(&["add", "a.txt"]);
            write(repo, "a.txt", "unstaged");
            state.repos.open(repo).await.unwrap().unwrap();
        }
        state.set_active_root(Some(a.to_string_lossy().into_owned()));
        let run = |args: &[&str]| git(&b, args);
        let snapshot = |repo: &Path| {
            (
                git(repo, &["show-ref", "--head"]),
                git(repo, &["symbolic-ref", "HEAD"]),
                std::fs::read(repo.join(".git/index")).unwrap(),
                std::fs::read(repo.join("a.txt")).unwrap(),
            )
        };
        let config = |repo: &Path| std::fs::read(repo.join(".git/config")).unwrap();
        let a_before = (snapshot(&a), config(&a));
        let b_before = snapshot(&b);
        let old = config(&b);
        let request = json!({"type":"local","name":"topic","root":b,"currentBranch":"main",
            "expectedHash":run(&["rev-parse","refs/heads/topic"]).trim(),"expectedHead":run(&["rev-parse","HEAD"]).trim(),
            "arg":run(&["for-each-ref","--format=%(upstream:short)","refs/heads/topic"]).trim()});
        let target = TrackedBranch::capture(&state, &request, None)
            .await
            .unwrap();
        let props = target.props();
        assert_eq!(props["root"], json!(b));
        assert_eq!(props["branch"], "topic");
        assert_eq!(props["initial"], "refs/remotes/origin/main");
        let selected = "refs/remotes/team/review/release/v2";
        assert!(props["choices"]
            .as_array()
            .unwrap()
            .contains(&json!({"value":selected,"label":"team/review/release/v2"})));
        assert_eq!(config(&b), old);
        let payload = json!({"upstream":selected});
        run(&["update-ref", selected, "HEAD^"]);
        assert!(target.apply(&state, &payload).await.is_err());
        assert_eq!(config(&b), old);
        run(&["update-ref", selected, "HEAD"]);
        run(&["update-ref", "refs/heads/topic", "HEAD^"]);
        assert!(target.apply(&state, &payload).await.is_err());
        assert!(TrackedBranch::capture(&state, &request, None)
            .await
            .is_err());
        assert_eq!(config(&b), old);
        run(&["update-ref", "refs/heads/topic", "HEAD"]);
        let target = TrackedBranch::capture(&state, &request, None)
            .await
            .unwrap();
        target.apply(&state, &payload).await.unwrap();
        assert_eq!(
            run(&["config", "branch.topic.remote"]).trim(),
            "team/review"
        );
        assert_eq!(
            run(&["config", "branch.topic.merge"]).trim(),
            "refs/heads/release/v2"
        );
        assert_eq!(
            run(&["for-each-ref", "--format=%(upstream)", "refs/heads/topic"]).trim(),
            selected
        );
        assert_eq!(snapshot(&b), b_before);
        assert_eq!((snapshot(&a), config(&a)), a_before);
    }

    #[test]
    fn tracked_branch_action_requires_one_explicit_local_repository() {
        for args in [
            json!({ "type": "local" }),
            json!({ "type": "local", "root": " " }),
            json!({ "type": "remote", "root": "/repo" }),
            json!({ "type": "local", "root": "/repo", "roots": ["/repo", "/another"] }),
        ] {
            assert!(tracked_branch_root(&args).is_err());
        }
        assert_eq!(
            tracked_branch_root(&json!({ "type": "local", "root": "/repo" })).unwrap(),
            "/repo"
        );
    }

    #[tokio::test]
    async fn tracked_branch_requires_an_explicit_available_choice_to_change_config() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup
            .repo("tracked-branch-choice")
            .canonicalize()
            .unwrap();
        let git = |args: &[&str]| crate::handlers::test_support::git(&dir, args);
        git(&["remote", "add", "origin", "/unused-fixture-origin"]);
        git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(&["update-ref", "refs/remotes/origin/develop", "HEAD"]);
        git(&["branch", "feature"]);
        git(&["branch", "-u", "origin/main", "feature"]);
        let state = test_state();
        state.repos.open(&dir).await.unwrap().unwrap();
        let head = git(&["rev-parse", "HEAD"]);
        let request = json!({"type":"local","root":dir,"name":"feature","currentBranch":"main",
            "expectedHash":head.trim(),"expectedHead":head.trim(),"arg":"origin/main"});
        let target = TrackedBranch::capture(&state, &request, None)
            .await
            .unwrap();
        for payload in [
            json!({}),
            json!({ "upstream": "" }),
            json!({ "upstream": "refs/remotes/origin/missing" }),
            json!({ "upstream": "refs/remotes/origin/main" }),
            json!({ "upstream": "refs/heads/main" }),
        ] {
            assert!(target.apply(&state, &payload).await.is_err());
            assert_eq!(
                git(&["config", "--get", "branch.feature.merge"]).trim(),
                "refs/heads/main"
            );
        }
        let change = json!({ "upstream": "refs/remotes/origin/develop" });
        git(&["branch", "--unset-upstream", "feature"]);
        assert!(target.apply(&state, &change).await.is_err());
        assert!(TrackedBranch::capture(&state, &request, None)
            .await
            .is_err());
        let mut unset = request;
        unset["arg"] = Value::Null;
        let new = TrackedBranch::capture(&state, &unset, None).await.unwrap();
        assert_eq!(new.props()["initial"], Value::Null);
        new.apply(&state, &change).await.unwrap();
        assert_eq!(
            git(&["config", "--get", "branch.feature.merge"]).trim(),
            "refs/heads/develop"
        );
        assert_eq!(git(&["branch", "--show-current"]).trim(), "main");
    }

    #[tokio::test]
    async fn first_changed_path_finds_the_range_file() {
        let dir = crate::handlers::test_support::init_repo("first-changed");
        crate::handlers::test_support::write(&dir, "c.txt", "c\n");
        crate::handlers::test_support::commit_all(&dir, "add c");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        let path = first_changed_path(&state.executor, &root, "HEAD^", "HEAD")
            .await
            .unwrap();
        assert_eq!(path.as_deref(), Some("c.txt"));
        // WORKTREE sentinel on either side diffs against the working tree instead
        // of passing literal "WORKTREE" to git.
        crate::handlers::test_support::write(&dir, "a.txt", "modified in worktree\n");
        let wt_after = first_changed_path(&state.executor, &root, "HEAD", "WORKTREE")
            .await
            .unwrap();
        assert_eq!(wt_after.as_deref(), Some("a.txt"));
        let wt_before = first_changed_path(&state.executor, &root, "WORKTREE", "HEAD")
            .await
            .unwrap();
        assert_eq!(wt_before.as_deref(), Some("a.txt"));
        assert_eq!(
            first_changed_path(&state.executor, &root, "WORKTREE", "WORKTREE")
                .await
                .unwrap(),
            None
        );
        // An option-like revision is rejected before git runs.
        assert!(first_changed_path(&state.executor, &root, "-x", "HEAD")
            .await
            .is_err());
        assert!(first_changed_path(&state.executor, &root, "-x", "WORKTREE")
            .await
            .is_err());
    }

    #[tokio::test]
    async fn compare_refs_resolves_without_path_and_checks_boundaries() {
        let dir = crate::handlers::test_support::init_repo("compare-refs");
        crate::handlers::test_support::git(&dir, &["tag", "v0"]);
        crate::handlers::test_support::write(&dir, "b.txt", "b\n");
        crate::handlers::test_support::commit_all(&dir, "add b");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();

        // Unopened repository is rejected.
        assert!(
            resolve_compare_refs_request(&state, &root, None, "v0", "HEAD")
                .await
                .is_err()
        );

        state.repos.open(Path::new(&root)).await.unwrap();

        // Repository-level comparison (Tag submenu omits `path`) falls back to the first changed file.
        let req = resolve_compare_refs_request(&state, &root, None, "v0", "HEAD")
            .await
            .unwrap()
            .expect("expected a diff request for v0..HEAD");
        assert_eq!(req.path, "b.txt");
        assert_eq!(req.before.as_deref(), Some("v0"));
        assert_eq!(req.after.as_deref(), Some("HEAD"));

        // Identical revisions return None cleanly without error.
        assert!(
            resolve_compare_refs_request(&state, &root, None, "HEAD", "HEAD")
                .await
                .unwrap()
                .is_none()
        );

        // Path traversal is rejected even when explicitly provided.
        let err = resolve_compare_refs_request(&state, &root, Some("../escape"), "v0", "HEAD")
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid");
    }

    /// `dropSelected` uses the in-memory commit editor: the commit loses the
    /// selected file while unrelated local edits survive.
    #[tokio::test]
    async fn drop_selected_changes_keeps_unrelated_local_edits() {
        let dir = crate::handlers::test_support::init_repo("drop-selected");
        crate::handlers::test_support::write(&dir, "b.txt", "b\n");
        crate::handlers::test_support::commit_all(&dir, "add b");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let hash = crate::handlers::test_support::git(&dir, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        // An unrelated local edit must not be rolled back.
        crate::handlers::test_support::write(&dir, "a.txt", "local edit\n");
        let state = test_state();
        let change = change_at(&root, "b.txt", rebased_types::ChangeStatus::Added);

        let value = drop_selected_changes(&state, &root, &hash, &[change])
            .await
            .unwrap();
        assert_eq!(value["workingTree"], true);
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "local edit\n"
        );
        assert!(!dir.join("b.txt").exists());
        // The in-memory edit rewrites the commit without that file (the
        // commit itself stays, now empty) — `commit.rollback` never ran.
        assert_eq!(
            crate::handlers::test_support::git(&dir, &["show", "--name-only", "--format=", "HEAD"])
                .trim(),
            ""
        );
        assert_eq!(
            crate::handlers::test_support::git(&dir, &["log", "--format=%s"]).trim(),
            "add b\ninitial"
        );
    }

    #[tokio::test]
    async fn drop_selected_changes_preserves_unrelated_staged_changes() {
        let dir = crate::handlers::test_support::init_repo("drop-selected-staged");
        crate::handlers::test_support::write(&dir, "b.txt", "b\n");
        crate::handlers::test_support::commit_all(&dir, "add b");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let hash = crate::handlers::test_support::git(&dir, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        crate::handlers::test_support::write(&dir, "staged.txt", "staged content\n");
        crate::handlers::test_support::git(&dir, &["add", "staged.txt"]);
        crate::handlers::test_support::write(&dir, "staged.txt", "worktree content\n");
        let staged_before =
            crate::handlers::test_support::git(&dir, &["ls-files", "--stage", "-z", "staged.txt"]);

        let state = test_state();
        let change = change_at(&root, "b.txt", rebased_types::ChangeStatus::Added);
        drop_selected_changes(&state, &root, &hash, &[change])
            .await
            .unwrap();

        assert_eq!(
            crate::handlers::test_support::git(&dir, &["ls-files", "--stage", "-z", "staged.txt"]),
            staged_before
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("staged.txt")).unwrap(),
            "worktree content\n"
        );
        assert!(!dir.join("b.txt").exists());
    }

    /// `extractSelected` splits the selected file into its own commit.
    #[tokio::test]
    async fn extract_selected_changes_creates_a_separate_commit() {
        let dir = crate::handlers::test_support::init_repo("extract-selected");
        crate::handlers::test_support::write(&dir, "a.txt", "second\n");
        crate::handlers::test_support::write(&dir, "b.txt", "b\n");
        crate::handlers::test_support::commit_all(&dir, "second");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let hash = crate::handlers::test_support::git(&dir, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let state = test_state();
        let changes = load_commit_changes(&state.executor, &root, &[hash.clone()])
            .await
            .unwrap();
        let only_b: Vec<Change> = changes
            .into_iter()
            .filter(|change| change.path == "b.txt")
            .collect();
        assert_eq!(only_b.len(), 1);

        extract_selected_changes(&state, &root, &hash, &only_b, "extracted b")
            .await
            .unwrap();
        assert_eq!(
            crate::handlers::test_support::git(&dir, &["log", "--format=%s"]).trim(),
            "extracted b\nsecond\ninitial"
        );
        assert_eq!(
            crate::handlers::test_support::git(&dir, &["show", "--name-only", "--format=", "HEAD"])
                .trim(),
            "b.txt"
        );
        assert_eq!(
            crate::handlers::test_support::git(
                &dir,
                &["show", "--name-only", "--format=", "HEAD~1"]
            )
            .trim(),
            "a.txt"
        );
        // The working tree is unchanged.
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "second\n"
        );
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "b\n");
    }

    /// The Branches popup and the log menus send either the vendor id or the
    /// bare command; both end up in the same match arms.
    #[test]
    fn command_ids_lose_their_vendor_prefix() {
        for (id, expected) in [
            ("ideagittool.branch.checkout", "checkout"),
            ("ideagittool.tag.push", "push"),
            ("ideagittool.createBranch", "createBranch"),
            ("checkout", "checkout"),
            ("a.b.c", "c"),
            ("", ""),
        ] {
            assert_eq!(command_id(id), expected, "id {id:?}");
        }
    }

    /// `log.action branch` / `branches.runRef`: unknown or absent kinds are
    /// local branches, never tags.
    #[test]
    fn ref_kinds_default_to_local_branches() {
        assert_eq!(ref_kind_of(&json!({ "type": "tag" })), BranchRefKind::Tag);
        assert_eq!(
            ref_kind_of(&json!({ "type": "remote" })),
            BranchRefKind::Remote
        );
        assert_eq!(
            ref_kind_of(&json!({ "type": "local" })),
            BranchRefKind::Local
        );
        assert_eq!(ref_kind_of(&json!({})), BranchRefKind::Local);
        assert_eq!(
            ref_kind_of(&json!({ "type": "nonsense" })),
            BranchRefKind::Local
        );
    }

    /// Revisions are passed to git as arguments: option-like or multi-token
    /// values are refused before the command runs.
    #[test]
    fn revisions_cannot_look_like_git_options() {
        for good in ["HEAD", "HEAD~2", "v1.0", "abc123", " origin/main "] {
            assert!(validate_revision_arg(good).is_ok(), "revision {good:?}");
        }
        for bad in [
            "",
            "   ",
            "-x",
            "--exec=touch /tmp/x",
            "HEAD HEAD",
            "HEAD\t-x",
        ] {
            let error = validate_revision_arg(bad).unwrap_err();
            assert_eq!(error.code, "invalid", "revision {bad:?}");
        }
        // Surrounding whitespace is trimmed, the revision itself is not
        // split: a value git would read as two arguments never passes.
        assert!(validate_revision_arg(" HEAD ").is_ok());
    }

    /// `log.openTab` normalizes the frozen modes and rejects malformed
    /// filters / options instead of silently ignoring them.
    #[test]
    fn open_tab_requests_map_modes_and_reject_malformed_payloads() {
        let state = test_state();
        for (mode, expected) in [
            ("log", LogMode::Log),
            ("history", LogMode::History),
            ("fileHistory", LogMode::History),
            ("compare", LogMode::Compare),
            ("compareRefs", LogMode::Compare),
            ("unknown", LogMode::Log),
        ] {
            let req = open_tab_request(&state, &json!({ "mode": mode, "repoRoot": "/r" })).unwrap();
            assert!(req.mode == expected, "mode {mode:?}");
        }

        // Two roots imply a multi-repository tab unless `multi` is explicit.
        let req = open_tab_request(&state, &json!({ "repoRoots": ["/a", "/b"] })).unwrap();
        assert!(req.multi);
        let req = open_tab_request(
            &state,
            &json!({ "repoRoots": ["/a", "/b"], "multi": false }),
        )
        .unwrap();
        assert!(!req.multi);
        let req = open_tab_request(&state, &json!({ "repoRoot": "/a" })).unwrap();
        assert!(!req.multi);
        assert_eq!(req.repo_roots, vec!["/a".to_string()]);

        // Two refs without an explicit `compare` object compare each other.
        let req = open_tab_request(
            &state,
            &json!({ "mode": "compareRefs", "repoRoot": "/r", "refs": ["v1.0", "HEAD"] }),
        )
        .unwrap();
        let compare = req.compare.expect("compare range");
        assert_eq!(compare.ref_name, "v1.0");
        assert_eq!(compare.with, "HEAD");

        // `paths` seed the path filter when no full `filters` object is given.
        let req = open_tab_request(
            &state,
            &json!({ "repoRoot": "/r", "paths": ["src/a.rs"], "select": "abc" }),
        )
        .unwrap();
        assert_eq!(req.filters.paths, vec!["src/a.rs".to_string()]);
        assert_eq!(req.select.as_deref(), Some("abc"));

        // Malformed filters / options / compare objects are `invalid`.
        for bad in [
            json!({ "repoRoot": "/r", "filters": { "paths": "a" } }),
            json!({ "repoRoot": "/r", "options": { "sort": [1] } }),
            json!({ "repoRoot": "/r", "compare": { "refName": 1 } }),
        ] {
            let error = match open_tab_request(&state, &bad) {
                Ok(_) => panic!("params {bad} must be rejected"),
                Err(error) => error,
            };
            assert_eq!(error.code, "invalid", "params {bad}");
        }
    }

    /// `log:<tabId>` on a real repository: rows, details, file diffs and the
    /// host error codes of an unknown tab / method.
    #[tokio::test]
    async fn log_tab_serves_rows_details_and_diffs() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("log-tab");
        test_support::write(&dir, "b.txt", "second\n");
        test_support::commit_all(&dir, "second");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();

        let init = open_tab(
            &state,
            json!({ "mode": "log", "repoRoots": [root.clone()], "multi": false }),
        )
        .await
        .unwrap();
        let tab_id = init["tabId"].as_str().expect("tab id").to_string();
        assert_eq!(init["root"], root);

        let rows = tab_call(&state, &tab_id, "rows", json!({ "start": 0, "count": 10 }))
            .await
            .unwrap();
        let list = rows["rows"].as_array().expect("rows").clone();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["s"], "second");
        assert_eq!(list[1]["s"], "initial");
        let head = list[0]["h"].as_str().unwrap().to_string();

        // `details` of the selected commit.
        let details = tab_call(
            &state,
            &tab_id,
            "details",
            json!({ "hashes": [head.clone()] }),
        )
        .await
        .unwrap();
        assert!(!details.is_null());

        // `fileDiff` of the same commit against its parent.
        let diff = tab_call(
            &state,
            &tab_id,
            "fileDiff",
            json!({ "root": root, "path": "b.txt", "left": "HEAD^", "right": "HEAD" }),
        )
        .await
        .unwrap();
        assert_eq!(diff["path"], "b.txt");
        assert!(!diff["hunks"].as_array().unwrap().is_empty());

        // `showInLog` reuses the existing tab when the commit is loaded.
        let shown = crate::handlers::log::show_in_log(&state, &root, &head)
            .await
            .unwrap();
        assert_eq!(shown["tabId"], tab_id);
        assert_eq!(shown["selected"], true);

        // Unknown tab / instance method keep the frozen error codes.
        let error = tab_call(&state, "nope", "rows", json!({ "start": 0, "count": 1 }))
            .await
            .unwrap_err();
        assert_eq!(error.code, "notFound");
        let error = tab_call(&state, &tab_id, "nope", json!({}))
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalid");
        assert!(error.message.contains("no such instance method"));

        // Malformed params of a known method stay `invalid` as well.
        let error = tab_call(&state, &tab_id, "rows", json!({ "start": "x" }))
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalid");
        test_support::assert_clean(&dir);
    }

    /// A compare tab carries the range in its title, so the shell shows
    /// which two refs are compared.
    #[tokio::test]
    async fn compare_tabs_report_the_compared_range() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("log-compare");
        test_support::write(&dir, "b.txt", "second\n");
        test_support::commit_all(&dir, "second");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();

        let init = open_tab(
            &state,
            json!({ "mode": "compareRefs", "repoRoot": root, "refs": ["HEAD^", "HEAD"] }),
        )
        .await
        .unwrap();
        assert_eq!(init["title"], "HEAD^ vs HEAD");
        let tab_id = init["tabId"].as_str().expect("tab id").to_string();
        let rows = tab_call(&state, &tab_id, "rows", json!({ "start": 0, "count": 10 }))
            .await
            .unwrap();
        let list = rows["rows"].as_array().expect("rows").clone();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["s"], "second");
        // The engine keeps the whole history of the tab's repository.
        assert_eq!(rows["total"], 2);
        test_support::assert_clean(&dir);
    }
}

/// The typed Stage-2 params must serialize to exactly the frozen wire keys the
/// legacy `dispatch_namespace` / `dispatch_tab` routers read.
#[cfg(test)]
mod typed_wire_tests {
    use super::*;
    use crate::test_state;

    #[test]
    fn open_tab_params_round_trip_through_the_legacy_request() {
        let state = test_state();
        let params = LogOpenTabParams {
            repo_roots: Some(vec!["/repo".into()]),
            repo_root: None,
            mode: Some("compareRefs".into()),
            filters: None,
            paths: Some(vec!["src/a.rs".into()]),
            options: None,
            refs: Some(vec!["main".into(), "origin/main".into()]),
            compare: None,
            multi: Some(false),
            select: Some("abc".into()),
        };
        let value = serde_json::to_value(&params).unwrap();
        assert_eq!(value["repoRoots"], json!(["/repo"]));
        assert_eq!(value["paths"], json!(["src/a.rs"]));

        let request = open_tab_request(&state, &value).unwrap();
        assert_eq!(request.mode, LogMode::Compare);
        assert_eq!(request.repo_roots, vec!["/repo".to_string()]);
        assert_eq!(request.filters.paths, vec!["src/a.rs".to_string()]);
        assert_eq!(
            request.compare,
            Some(LogCompare {
                ref_name: "main".into(),
                with: "origin/main".into(),
            })
        );
        assert!(!request.multi);
        assert_eq!(request.select.as_deref(), Some("abc"));
    }

    #[test]
    fn tab_params_use_the_frozen_wire_keys() {
        let diff = serde_json::to_value(&LogOpenDiffParams {
            root: Some("/r".into()),
            path: "a.rs".into(),
            left: None,
            right: None,
            old_path: Some("b.rs".into()),
        })
        .unwrap();
        assert_eq!(diff["oldPath"], "b.rs");
        assert!(!diff.as_object().unwrap().contains_key("left"));

        let action = serde_json::to_value(&LogActionParams {
            command: "copy".into(),
            args: None,
        })
        .unwrap();
        assert_eq!(action, json!({ "command": "copy" }));

        let result: LogSelectRowResult = parse_result(json!({ "selected": true })).unwrap();
        assert!(result.selected);
        let picked: Option<Vec<String>> = parse_result(Value::Null).unwrap();
        assert!(picked.is_none());
    }
}
