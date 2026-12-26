//! `commit` namespace: Commit tool window, Shelf, Stash, changelists and the
//! file-level operations (p2-commit-web-summary.md §2.1).
//!
//! Dialog-driven methods follow the reference: the host opens the
//! `commit.*` dialog with the current selection as props, the webview
//! submits the final choice and the operation runs **before** the dialog
//! resolves (so a failure keeps the dialog open with the error strip).

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rebased_core::commit::changelists::ChangeLists;
use rebased_core::commit::stash::{StashApplyOutcome, StashFile, StashPushOptions};
use rebased_core::ops::engine;
use rebased_types::{
    Change, CommitIdentity, CommitOptionsState, CommitViewSettings, CommitViewState,
    DoubleClickAction, ShelfInfo,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager, State};

use crate::dialog_host::{emit_typed, show_dialog, DialogMethods, DialogStep};
use crate::errors::{
    bool_field, invalid, not_found, str_field, str_list_field, to_json, unknown_method,
};
use crate::handlers::dialog::{self, confirm_props};
use crate::handlers::ops::outcome_json;
use crate::handlers::{
    change_rows, changes_for_keys, open_external_path, require_open_repo, split_change_key,
    validate_repo_relative_path, write_clipboard,
};
use crate::rpc::RpcError;
use crate::windows::{self, DiffWindowRequest};
use crate::AppState;

/// Toast title for `commit.*` methods that do not already emit an error toast
/// internally or inline in `dispatch_inner`.
fn missing_error_toast_title(method: &str) -> Option<&'static str> {
    match method {
        "refresh" => Some("Refresh"),
        "setIncluded" => Some("Commit Files"),
        "setSettings" => Some("Commit Settings"),
        "commit" => Some("Commit"),
        "removeFromVcs" => Some("Remove from VCS"),
        "ignore" => Some("Ignore Files"),
        "newChangelist" => Some("New Changelist"),
        "shelve" => Some("Shelve Changes"),
        "unshelve" | "unshelveSilently" => Some("Unshelve Changes"),
        "deleteShelves" => Some("Delete Shelves"),
        "deleteShelfFiles" => Some("Delete Shelf Files"),
        "restoreShelves" => Some("Restore Shelves"),
        "cleanShelves" => Some("Clean Shelf"),
        "renameShelf" => Some("Rename Shelf"),
        "createPatch" => Some("Create Patch"),
        "copyPatch" => Some("Copy Patch"),
        "stashChanges" => Some("Stash Changes"),
        "showDiff" | "previewDiff" => Some("Show Diff"),
        "openSource" => Some("Open Source"),
        "resolveConflicts" => Some("Resolve Conflicts"),
        _ => None,
    }
}

/// Dispatches `commit.*`.
pub async fn dispatch(
    app: &AppHandle,
    state: &AppState,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    let result = dispatch_inner(app, state, method, params).await;
    if let Err(ref error) = result {
        if let Some(title) = missing_error_toast_title(method) {
            crate::events::emit_error_toast_if_not_cancelled(app, title, error);
        }
    }
    result
}

async fn dispatch_inner(
    app: &AppHandle,
    state: &AppState,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    let params = params.unwrap_or(Value::Null);
    let value = match method {
        "ready" => ready_state(state).await?,
        "refresh" => {
            state.commit.lock().await.refresh().await?;
            Value::Null
        }
        "setIncluded" => {
            let keys = str_list_field(&params, "keys");
            let value = bool_field(&params, "value");
            state.commit.lock().await.set_included(&keys, value)?;
            Value::Null
        }
        "setIncludedExactly" => {
            let keys = str_list_field(&params, "keys");
            select_commit_files(state, &keys).await.map_err(|error| {
                crate::events::emit_error_toast(app, "Commit Files", error.message.clone());
                error
            })?;
            Value::Null
        }
        "setSettings" => set_settings(state, &params).await?,
        "commit" => commit(app, state, &params).await?,
        "amendMessage" => {
            let root = str_field(&params, "root");
            let hash = str_field(&params, "hash");
            let message = state
                .commit
                .lock()
                .await
                .amend_message(root.as_deref(), hash.as_deref())
                .await?;
            Value::String(message)
        }
        "amendCandidates" => {
            let list = state.commit.lock().await.amend_candidates().await?;
            to_json(&list)?
        }
        "saveDraft" => {
            let message = str_field(&params, "message").unwrap_or_default();
            state.commit.lock().await.save_draft(&message)?;
            Value::Null
        }
        "defaultAuthor" => {
            let author = state.commit.lock().await.default_author().await?;
            Value::String(author)
        }
        "identity" => {
            let identity = state
                .commit
                .lock()
                .await
                .identity_for_root(str_field(&params, "root").as_deref())
                .await?;
            to_json(&identity)?
        }
        "setOptions" => {
            set_options(state, &params).await?;
            Value::Null
        }
        "rollback" => rollback(app, state, &params).await?,
        "addToVcs" => {
            let keys = str_list_field(&params, "keys");
            add_untracked(state, &keys).await.map_err(|error| {
                crate::events::emit_error_toast(app, "Add to VCS", error.message.clone());
                error
            })?;
            Value::Null
        }
        "removeFromVcs" => {
            let keys = str_list_field(&params, "keys");
            state.commit.lock().await.remove_from_vcs(&keys).await?;
            Value::Null
        }
        "ignore" => {
            let keys = str_list_field(&params, "keys");
            state.commit.lock().await.ignore(&keys)?;
            Value::Null
        }
        "deleteFiles" => {
            let keys = str_list_field(&params, "keys");
            if let Err(error) = confirmed_delete_files(state, &keys, |props| {
                show_dialog(app, &state.dialogs, "confirm", props, None)
            })
            .await
            {
                crate::events::emit_error_toast(app, "Delete Files", error.message.clone());
                return Err(error);
            }
            Value::Null
        }
        "newChangelist" => {
            if !new_changelist(app, state, &params).await? {
                return Ok(Value::Null);
            }
            Value::Null
        }
        "editChangelist" => {
            let edited = edit_changelist(app, state, &params)
                .await
                .map_err(|error| {
                    crate::events::emit_error_toast(app, "Edit Changelist", error.message.clone());
                    error
                })?;
            if !edited {
                return Ok(Value::Null);
            }
            Value::Null
        }
        "removeChangelist" => {
            let removed = confirmed_remove_changelist(state, &params, |props| {
                show_dialog(app, &state.dialogs, "confirm", props, None)
            })
            .await
            .map_err(|error| {
                crate::events::emit_error_toast(app, "Delete Changelist", error.message.clone());
                error
            })?;
            if !removed {
                return Ok(Value::Null);
            }
            Value::Null
        }
        "setActiveChangelist" => {
            activate_changelist(state, &params).await.map_err(|error| {
                crate::events::emit_error_toast(
                    app,
                    "Set Active Changelist",
                    error.message.clone(),
                );
                error
            })?;
            Value::Null
        }
        "moveToChangelist" => move_to_changelist(state, &params).await.map_err(|error| {
            crate::events::emit_error_toast(
                app,
                "Move to Another Changelist",
                error.message.clone(),
            );
            error
        })?,
        "shelve" => shelve(app, state, &params).await?,
        "shelveSilently" => {
            let keys = params
                .get("keys")
                .and_then(Value::as_array)
                .ok_or_else(|| invalid("Select the files to shelve."))?;
            let keys: Vec<_> = keys
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| invalid("Select the files to shelve."))
                })
                .collect::<Result<_, _>>()?;
            state
                .commit
                .lock()
                .await
                .shelve_silently(&keys)
                .await
                .map_err(|error| {
                    let error = RpcError::from(error);
                    crate::events::emit_error_toast(app, "Shelve Changes", error.message.clone());
                    error
                })?;
            Value::Null
        }
        "unshelve" => unshelve(app, state, &params).await?,
        "unshelveSilently" => {
            let ids = str_list_field(&params, "ids");
            let paths = non_empty_list(&params, "paths");
            state
                .commit
                .lock()
                .await
                .unshelve_silently(&ids, paths.as_deref())
                .await?;
            Value::Null
        }
        "deleteShelves" => {
            let ids = str_list_field(&params, "ids");
            let mut commit = state.commit.lock().await;
            let view = commit.build_state().await?;
            // Shelves already in "Recently Deleted" are removed for good.
            let permanently = shelves_in_recycle_bin(&view.shelves, &ids);
            commit.delete_shelves(&ids, permanently)?;
            Value::Null
        }
        "deleteShelfFiles" => {
            let id = require_id(&params, "commit.deleteShelfFiles")?;
            let paths = str_list_field(&params, "paths");
            state.commit.lock().await.delete_shelf_files(&id, &paths)?;
            Value::Null
        }
        "restoreShelves" => {
            let ids = str_list_field(&params, "ids");
            state.commit.lock().await.restore_shelves(&ids)?;
            Value::Null
        }
        "cleanShelves" => clean_shelves(app, state, &params).await?,
        "renameShelf" => rename_shelf(app, state, &params).await?,
        "createPatch" => create_patch(app, state, &params).await?,
        "copyPatch" => {
            let keys = str_list_field(&params, "keys");
            let patch = state
                .commit
                .lock()
                .await
                .create_patch(&keys, false, None)
                .await?;
            write_clipboard(app, &patch)?;
            Value::Null
        }
        "importPatches" => {
            let dialog_app = app.clone();
            let imported = import_patches(state, &params, move |root| async move {
                tauri::async_runtime::spawn_blocking(move || {
                    use tauri_plugin_dialog::DialogExt;
                    dialog_app
                        .dialog()
                        .file()
                        .set_title(format!("Import Patches into {root}"))
                        .set_directory(root)
                        .blocking_pick_files()
                })
                .await
                .map_err(|e| RpcError::new("unknown", format!("file picker task failed: {e}")))
            })
            .await
            .map_err(|error| {
                crate::events::emit_error_toast(app, "Import Patches", error.message.clone());
                error
            })?;
            if !imported {
                return Ok(Value::Null);
            }
            Value::Null
        }
        "shelfDiff" => shelf_diff(app, state, &params, false).await?,
        "shelfCompareWithLocal" => shelf_diff(app, state, &params, true).await?,
        "shelfCreatePatch" => shelf_patch(app, state, &params, false).await?,
        "shelfCopyPatch" => shelf_patch(app, state, &params, true).await?,
        "stashChanges" => stash_changes(app, state, &params).await?,
        "stashFiles" => {
            let root = params["root"]
                .as_str()
                .ok_or_else(|| invalid("commit.stashFiles requires a root"))?;
            let hash = params["hash"]
                .as_str()
                .or_else(|| params["ref"].as_str())
                .ok_or_else(|| invalid("commit.stashFiles requires a hash"))?;
            let files = unstash_view_files(state, root, hash).await?;
            to_json(&files)?
        }
        "stashApply" => {
            let root = str_field(&params, "root")
                .ok_or_else(|| invalid("commit.stashApply requires a root"))?;
            let hash = str_field(&params, "ref")
                .ok_or_else(|| invalid("commit.stashApply requires a stash hash"))?;
            let pop = bool_field(&params, "pop");
            let title = if pop {
                "Could not pop stash"
            } else {
                "Could not apply stash"
            };
            let outcome = apply_stash_row(
                state,
                &root,
                &hash,
                pop,
                bool_field(&params, "reinstateIndex"),
            )
            .await
            .map_err(|error| {
                crate::events::emit_error_toast(app, title, error.message.clone());
                error
            })?;
            if let Some(repo) = state.repos.get(&root) {
                let _ = repo.refresh().await;
            }
            if let Err(error) = require_stash_applied(&outcome) {
                crate::events::emit_error_toast(app, title, error.message);
            }
            to_json(&outcome)?
        }
        "unstashAs" => unstash_as(app, state, &params).await.map_err(|error| {
            crate::events::emit_error_toast(app, "Unstash Changes", error.message.clone());
            error
        })?,
        "stashDrop" => {
            let root = str_field(&params, "root")
                .ok_or_else(|| invalid("commit.stashDrop requires a root"))?;
            let hash = str_field(&params, "ref")
                .ok_or_else(|| invalid("commit.stashDrop requires a stash hash"))?;
            confirmed_stash_delete(app, state, &root, Some(&hash))
                .await
                .map_err(|error| report_stash_delete_error(app, error))?;
            Value::Null
        }
        "stashClear" => {
            let root = str_field(&params, "root")
                .ok_or_else(|| invalid("commit.stashClear requires a root"))?;
            confirmed_stash_delete(app, state, &root, None)
                .await
                .map_err(|error| report_stash_delete_error(app, error))?;
            Value::Null
        }
        "stashDiff" => stash_diff(app, state, &params).await?,
        "showDiff" | "previewDiff" => show_diff(app, state, &params).await?,
        "openSource" => open_source(state, &params)?,
        "copyPath" => copy_path(state, &params, |text| write_clipboard(app, text))
            .await
            .map_err(|error| {
                crate::events::emit_error_toast(app, "Copy Path/Reference", error.message.clone());
                error
            })?,
        "resolveConflicts" => {
            match str_field(&params, "root") {
                Some(root) => {
                    dialog::start_conflicts_dialog(app, state, &root).await?;
                }
                None => {
                    let started = dialog::start_conflicts_for_open_repos(app, state).await?;
                    if started == 0 {
                        return Err(invalid("There are no conflicts to resolve"));
                    }
                }
            }
            Value::Null
        }
        "mergeConflict" => merge_conflict(app, state, &params).await?,
        "acceptYours" | "acceptTheirs" | "revertResolved" => {
            conflict_action(state, method, &params)
                .await
                .map_err(|error| {
                    crate::events::emit_error_toast(app, "Merge Conflicts", error.message.clone());
                    error
                })?
        }
        "operation" => operation(app, state, &params).await.map_err(|error| {
            crate::events::emit_error_toast(app, "Git Operation", error.message.clone());
            error
        })?,
        other => return Err(unknown_method("commit", other)),
    };
    if is_mutating(method) {
        broadcast_state(app, state).await?;
    }
    Ok(value)
}

// Do not follow the leaf: deleting a symlink removes the link, not its target.
// The actual unlink remains in the core, with its own descriptor-relative checks.
fn delete_file_version(change: &Change) -> Result<impl Eq, RpcError> {
    let changed = || {
        invalid(format!(
            "File changed; review before deleting: {}",
            change.path
        ))
    };
    let mut path = PathBuf::from(&change.root);
    let mut components = Path::new(&change.path).components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(changed());
        };
        if name.eq_ignore_ascii_case(".git") {
            return Err(changed());
        }
        path.push(name);
        let meta = std::fs::symlink_metadata(&path).map_err(|_| changed())?;
        if components.peek().is_some() {
            if !meta.is_dir() {
                return Err(changed());
            }
            continue;
        }
        if !meta.is_file() && !meta.is_symlink() {
            return Err(changed());
        }
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
        };
        #[cfg(not(unix))]
        let identity = meta.created().map_err(|_| changed())?;
        return Ok((
            identity,
            meta.file_type(),
            meta.len(),
            meta.modified().map_err(|_| changed())?,
        ));
    }
    Err(changed())
}

async fn add_untracked(state: &AppState, keys: &[String]) -> Result<(), RpcError> {
    let mut commit = state.commit.lock().await;
    let root = state
        .active_root()
        .ok_or_else(|| invalid("No active repository"))?;
    if keys.is_empty()
        || !keys
            .iter()
            .all(|key| key.split_once('\0').is_some_and(|(r, _)| r == root))
    {
        return Err(invalid(
            "The selection or repository changed. Refresh and try again.",
        ));
    }
    commit.add_to_vcs(keys).await?;
    Ok(())
}

async fn confirmed_delete_files<F>(
    state: &AppState,
    keys: &[String],
    confirm: impl FnOnce(Value) -> F,
) -> Result<(), RpcError>
where
    F: std::future::Future<Output = Result<Option<Value>, RpcError>>,
{
    use rebased_core::commit::change_key_of;

    let view = state.commit.lock().await.build_state().await?;
    let mut changes = changes_for_keys(&view, keys);
    let mut seen = std::collections::HashSet::new();
    changes.retain(|c| {
        c.status != rebased_types::ChangeStatus::Deleted && seen.insert(change_key_of(c))
    });
    if changes.is_empty() {
        return Ok(());
    }
    let versions = changes
        .iter()
        .map(delete_file_version)
        .collect::<Result<Vec<_>, _>>()?;
    let details = changes
        .iter()
        .map(|c| format!("{}: {}", c.root, c.path))
        .collect::<Vec<_>>()
        .join("\n");
    let props = confirm_props(
        "Delete Files",
        &format!(
            "Permanently delete {} file(s)? This cannot be undone.",
            changes.len()
        ),
        &[("Delete", true), ("Cancel", false)],
        Some(&details),
    );
    if confirm(props)
        .await?
        .as_ref()
        .and_then(dialog::chosen_button)
        .as_deref()
        == Some("Delete")
    {
        let mut commit = state.commit.lock().await;
        for (change, version) in changes.iter().zip(versions) {
            if delete_file_version(change)? != version {
                return Err(invalid(
                    "Files changed while confirming; review them and try again",
                ));
            }
        }
        // Never pass the original selection: stale keys not shown in the dialog
        // could have become valid again while it was open.
        let approved: Vec<_> = changes.iter().map(change_key_of).collect();
        commit.delete_files(&approved)?;
    }
    Ok(())
}

/// Methods that change the repository / persisted state (the `commit.state`
/// event is broadcast after them).
fn is_mutating(method: &str) -> bool {
    !matches!(
        method,
        "ready"
            | "amendMessage"
            | "amendCandidates"
            | "defaultAuthor"
            | "identity"
            | "stashFiles"
            | "shelfDiff"
            | "shelfCompareWithLocal"
            | "shelfCreatePatch"
            | "shelfCopyPatch"
            | "copyPatch"
            | "copyPath"
            | "showDiff"
            | "previewDiff"
            | "openSource"
            | "stashDiff"
            | "mergeConflict"
            | "resolveConflicts"
    )
}

/// Typed Stage-2 counterpart of the `commit` / `state` event.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct CommitStateEvent {
    pub state: CommitViewState,
}

/// Broadcasts typed `CommitStateEvent`.
pub async fn broadcast_state(app: &AppHandle, state: &AppState) -> Result<(), RpcError> {
    let snapshot = state.commit.lock().await.build_state().await?;
    emit_typed(app, &CommitStateEvent { state: snapshot });
    Ok(())
}

/// `commit.ready` payload `{ state, draft }` (also used by the smoke test).
pub async fn ready_state(state: &AppState) -> Result<Value, RpcError> {
    let (view, draft) = state.commit.lock().await.ready().await?;
    Ok(json!({ "state": to_json(&view)?, "draft": draft }))
}

async fn set_settings(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let mut commit = state.commit.lock().await;
    let mut settings = commit.settings()?;
    apply_view_settings_patch(&mut settings, params);
    commit.set_settings(&settings)?;
    Ok(Value::Null)
}

/// Applies a `Partial<CommitViewSettings>` patch.
pub fn apply_view_settings_patch(settings: &mut CommitViewSettings, patch: &Value) {
    if let Some(v) = patch.get("groupByDirectory").and_then(Value::as_bool) {
        settings.group_by_directory = v;
    }
    if let Some(v) = patch.get("groupByRepository").and_then(Value::as_bool) {
        settings.group_by_repository = v;
    }
    if let Some(v) = patch.get("showIgnored").and_then(Value::as_bool) {
        settings.show_ignored = v;
    }
    if let Some(v) = patch.get("showDiffPreview").and_then(Value::as_bool) {
        settings.show_diff_preview = v;
    }
    if let Some(v) = patch.get("showRecycledShelves").and_then(Value::as_bool) {
        settings.show_recycled_shelves = v;
    }
    if let Some(v) = patch.get("doubleClick").and_then(Value::as_str) {
        settings.double_click = if v == "source" {
            DoubleClickAction::Source
        } else {
            DoubleClickAction::Diff
        };
    }
}

async fn set_options(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let mut commit = state.commit.lock().await;
    let mut options: CommitOptionsState = commit.options()?;
    if let Some(v) = params.get("author").and_then(Value::as_str) {
        options.author = v.to_string();
    }
    if let Some(v) = params.get("signOff").and_then(Value::as_bool) {
        options.sign_off = v;
    }
    if let Some(v) = params.get("extraMoveCommit").and_then(Value::as_bool) {
        options.extra_move_commit = v;
    }
    commit.set_options(&options)?;
    Ok(Value::Null)
}

// ---------------------------------------------------------------- commit

async fn commit(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let message = str_field(params, "message").unwrap_or_default();
    let amend = bool_field(params, "amend");
    let amend_hash = str_field(params, "amendHash");
    let amend_root = str_field(params, "amendRoot");
    let keys = str_list_field(params, "keys");
    let push = bool_field(params, "push");
    let retry_token = str_field(params, "retryToken");
    let expected_head = str_field(params, "expectedAmendHead");
    let expected_branch = str_field(params, "expectedAmendBranch");
    let intent = rebased_core::commit::service::CommitIntent {
        push,
        no_verify: bool_field(params, "noVerify"),
        retry_token: retry_token.as_deref(),
        expected_amend_head: expected_head.as_deref(),
        expected_amend_branch: expected_branch.as_deref(),
    };
    let outcome = {
        let mut commit = state.commit.lock().await;
        commit
            .commit_with_target(
                &message,
                amend,
                amend_hash.as_deref(),
                amend_root.as_deref(),
                &keys,
                false,
                intent,
            )
            .await?
    };
    if outcome.ok && push {
        for (index, root) in outcome.committed_roots.iter().enumerate() {
            let Some(target) = outcome
                .push_targets
                .iter()
                .find(|target| &target.root == root)
            else {
                crate::events::emit_error_toast(
                    app,
                    "Committed, not pushed",
                    format!(
                        "Could not verify the committed branch. Use Push to review: {}",
                        outcome.committed_roots[index..].join(", ")
                    ),
                );
                break;
            };
            match crate::handlers::ops::open_push_dialog_for_commit(app, state, target).await {
                Ok(Some(_)) => {}
                Ok(None) => {
                    crate::events::emit_error_toast(
                        app,
                        "Committed, not pushed",
                        format!(
                            "Push was cancelled. Use Push to retry: {}",
                            outcome.committed_roots[index..].join(", ")
                        ),
                    );
                    break;
                }
                Err(error) => {
                    crate::events::emit_error_toast(
                        app,
                        "Committed, not pushed",
                        format!(
                            "Push failed for {root}: {}. Use Push to retry: {}",
                            error.message,
                            outcome.committed_roots[index..].join(", ")
                        ),
                    );
                    break;
                }
            }
        }
    }
    Ok(json!({
        "ok": outcome.ok,
        "error": outcome.error,
        "hookFailed": outcome.hook_failed,
        "retryToken": outcome.retry_token
    }))
}

// ---------------------------------------------------------------- dialogs

fn rollback_props(view: &CommitViewState, keys: &[String]) -> Result<Value, RpcError> {
    let files = changes_for_keys(view, keys);
    if files.len() != keys.len() {
        return Err(invalid(
            "The rollback selection changed. Refresh and try again.",
        ));
    }
    Ok(json!({
        "files": files,
        "selected": keys,
        "groupByDirectory": view.settings.group_by_directory,
    }))
}

fn rollback_selection(allowed: &[String], payload: &Value) -> Result<Vec<String>, RpcError> {
    let keys = dialog::require_keys(payload, "commit.rollback")?;
    if payload["keys"].as_array().map(Vec::len) != Some(keys.len())
        || keys.iter().any(|key| !allowed.contains(key))
    {
        return Err(invalid(
            "Only files selected in this rollback dialog can be rolled back.",
        ));
    }
    Ok(keys)
}

struct RollbackDialog {
    allowed: Vec<String>,
    snapshot: rebased_core::commit::service::RollbackSnapshot,
}

async fn prepare_rollback(
    state: &AppState,
    keys: Vec<String>,
) -> Result<(Value, RollbackDialog), RpcError> {
    let mut service = state.commit.lock().await;
    let snapshot = service.rollback_snapshot(&keys).await?;
    let view = service.build_state().await?;
    let props = rollback_props(&view, &keys)?;
    if snapshot.files() != changes_for_keys(&view, &keys) {
        return Err(invalid(
            "The rollback selection changed. Refresh and try again.",
        ));
    }
    Ok((
        props,
        RollbackDialog {
            allowed: keys,
            snapshot,
        },
    ))
}

async fn apply_rollback(
    state: &AppState,
    dialog: &RollbackDialog,
    payload: Value,
) -> Result<Value, RpcError> {
    let keys = rollback_selection(&dialog.allowed, &payload)?;
    let delete_added = bool_field(&payload, "deleteAdded");
    state
        .commit
        .lock()
        .await
        .rollback_confirmed(&dialog.snapshot, &keys, delete_added)
        .await?;
    Ok(Value::Null)
}

async fn rollback(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let keys = crate::handlers::dialog::require_keys(params, "commit.rollback")?;
    let (props, plan) = prepare_rollback(state, keys).await.map_err(|error| {
        crate::events::emit_error_toast(app, "Rollback", error.message.clone());
        error
    })?;
    let plan = Arc::new(plan);
    let app_handle = app.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let plan = Arc::clone(&plan);
        async move {
            let state = app.state::<AppState>();
            apply_rollback(&state, &plan, payload).await
        }
    });
    show_dialog(app, &state.dialogs, "commit.rollback", props, Some(methods)).await?;
    Ok(Value::Null)
}

fn changelist_fields(payload: &Value) -> Result<(String, Option<&str>), RpcError> {
    let name =
        str_field(payload, "name").ok_or_else(|| invalid("Changelist name cannot be empty"))?;
    // A comment is free-form text, not an identifier. Clearing it removes it.
    let comment = payload
        .get("comment")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty());
    Ok((name, comment))
}

// Both commands come from a single scoped Commit tab. Never widen a missing,
// mixed or stale selection into a replacement for the workspace's checked set.
async fn select_commit_files(state: &AppState, keys: &[String]) -> Result<(), RpcError> {
    let mut commit = state.commit.lock().await;
    let root = state
        .active_root()
        .ok_or_else(|| invalid("No active repository."))?;
    let mut seen = std::collections::HashSet::new();
    if keys.is_empty()
        || keys.iter().any(|key| {
            !seen.insert(key) || key.split_once('\0').map(|(r, _)| r) != Some(root.as_str())
        })
    {
        return Err(invalid("Select changes from the active repository."));
    }
    validate_change_keys(state, keys, true).await?;
    if state.active_root().as_deref() != Some(root.as_str()) {
        return Err(invalid("The repository changed. Select the files again."));
    }
    commit.set_included_exactly(keys)?;
    Ok(())
}

async fn submit_new_changelist(
    state: &AppState,
    keys: &[String],
    payload: &Value,
) -> Result<Value, RpcError> {
    let (name, comment) = changelist_fields(payload)?;
    let make_active = payload
        .get("makeActive")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut commit = state.commit.lock().await;
    if commit.changelists().find_by_name(&name).is_some() {
        return Err(invalid("A changelist with this name already exists."));
    }
    // Empty is a legitimate request for an empty list. A non-empty request
    // comes from a scoped Commit tab and must retain every original key.
    if let Some(first) = keys.first() {
        let root = first
            .split_once('\0')
            .ok_or_else(|| invalid("Invalid change key."))?
            .0;
        let mut seen = std::collections::HashSet::new();
        if keys
            .iter()
            .any(|key| !seen.insert(key) || key.split_once('\0').map(|(r, _)| r) != Some(root))
        {
            return Err(invalid("Choose changes from a single repository."));
        }
        if state.active_root().as_deref() != Some(root) {
            return Err(invalid("The repository changed. Reopen New Changelist."));
        }
        validate_changelist_keys(state, keys).await?;
        if state.active_root().as_deref() != Some(root) {
            return Err(invalid("The repository changed. Reopen New Changelist."));
        }
    }
    commit.new_changelist(&name, comment, make_active, Some(keys))?;
    Ok(Value::Null)
}

async fn new_changelist(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
) -> Result<bool, RpcError> {
    let keys = str_list_field(params, "keys");
    let existing = changelist_names(state).await;
    let props = json!({
        "mode": "new",
        "name": "",
        "comment": "",
        "makeActive": true,
        "existing": existing,
    });
    let app_handle = app.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let keys = keys.clone();
        async move { submit_new_changelist(&app.state::<AppState>(), &keys, &payload).await }
    });
    Ok(show_dialog(
        app,
        &state.dialogs,
        "commit.changelist",
        props,
        Some(methods),
    )
    .await?
    .is_some())
}

impl CommitChangelistTarget {
    fn parse(params: &Value) -> Result<Self, RpcError> {
        let mut target: Self = serde_json::from_value(params.clone())
            .map_err(|_| invalid("Select one changelist in the active repository."))?;
        target.keys.sort();
        Ok(target)
    }

    // Edit and activation affect workspace metadata, not file assignments.
    // Match exactly what forRepository() could have shown for this root.
    fn check_visible(&self, state: &AppState, lists: &ChangeLists) -> Result<(), RpcError> {
        let stale = || invalid("The changelist or repository changed. Refresh and try again.");
        if state.active_root().as_deref() != Some(self.root.as_str())
            || state.repos.get(&self.root).is_none()
            || lists.metadata(&self.id).is_none()
        {
            return Err(stale());
        }
        let mut visible = lists.assigned_keys(&self.id);
        let has_files = !visible.is_empty();
        visible.retain(|key| {
            key.split_once('\0')
                .is_some_and(|(root, _)| root == self.root)
        });
        visible.sort();
        if (visible.is_empty() && has_files && lists.active_id() != self.id) || visible != self.keys
        {
            return Err(stale());
        }
        Ok(())
    }
}

async fn activate_changelist(state: &AppState, params: &Value) -> Result<(), RpcError> {
    let target = CommitChangelistTarget::parse(params)?;
    let mut commit = state.commit.lock().await;
    target.check_visible(state, commit.changelists())?;
    if commit.changelists().active_id() == target.id {
        return Err(invalid("This changelist is already active."));
    }
    commit.set_active_changelist(&target.id)?;
    Ok(())
}

/// Props of `commit.changelist` in edit mode: the name list excludes the
/// edited changelist itself, so the dialog does not disable OK with a
/// duplicate-name error right after opening.
fn edit_changelist_props(lists: &ChangeLists, id: &str) -> Result<Value, RpcError> {
    let (name, comment, active) = lists
        .metadata(id)
        .ok_or_else(|| not_found(format!("changelist not found: {id}")))?;
    Ok(json!({
        "mode": "edit",
        "name": name,
        "comment": comment.unwrap_or_default(),
        "makeActive": active,
        "existing": lists.names_except(id),
    }))
}

async fn submit_edit_changelist(
    state: &AppState,
    target: &CommitChangelistTarget,
    shown: &Value,
    payload: &Value,
) -> Result<Value, RpcError> {
    let id = &target.id;
    let (name, comment) = changelist_fields(payload)?;
    let make_active = bool_field(payload, "makeActive");
    let mut commit = state.commit.lock().await;
    target.check_visible(state, commit.changelists())?;
    let (prior_name, prior_comment, was_active) = commit
        .changelists()
        .metadata(id)
        .ok_or_else(|| not_found("The changelist no longer exists."))?;
    if shown["name"] != prior_name
        || shown["comment"] != prior_comment.unwrap_or_default()
        || shown["makeActive"] != was_active
    {
        return Err(invalid("The changelist changed. Reopen it before editing."));
    }
    if prior_name != name && commit.changelists().find_by_name(&name).is_some() {
        return Err(invalid("A changelist with this name already exists."));
    }
    commit
        .changelists_mut()
        .edit_with_activation(id, &name, comment, make_active)?;
    Ok(Value::Null)
}

async fn edit_changelist(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
) -> Result<bool, RpcError> {
    let target = CommitChangelistTarget::parse(params)?;
    // Do not build_state() here: opening and cancelling an edit is read-only.
    let props = {
        let commit = state.commit.lock().await;
        target.check_visible(state, commit.changelists())?;
        edit_changelist_props(commit.changelists(), &target.id)?
    };
    let app_handle = app.clone();
    let shown = props.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let target = target.clone();
        let shown = shown.clone();
        async move { submit_edit_changelist(&app.state::<AppState>(), &target, &shown, &payload).await }
    });
    Ok(show_dialog(
        app,
        &state.dialogs,
        "commit.changelist",
        props,
        Some(methods),
    )
    .await?
    .is_some())
}

async fn confirmed_remove_changelist<F>(
    state: &AppState,
    params: &Value,
    confirm: impl FnOnce(Value) -> F,
) -> Result<bool, RpcError>
where
    F: std::future::Future<Output = Result<Option<Value>, RpcError>>,
{
    use rebased_core::commit::changelists::DEFAULT_ID;
    let stale = || invalid("The changelist or repository changed. Refresh and try again.");
    let request = CommitChangelistTarget::parse(params)?;
    let in_root = |key: &String| {
        key.split_once('\0')
            .is_some_and(|(root, path)| root == request.root && !path.is_empty())
    };
    if !request.keys.iter().all(in_root) || request.keys.windows(2).any(|w| w[0] == w[1]) {
        return Err(stale());
    }
    // The Commit sidebar shows one repository; list membership spans the workspace.
    // Read the full assignment without sync(), which can persist changes even on Cancel.
    let snapshot = |lists: &ChangeLists| {
        if state.active_root().as_deref() != Some(request.root.as_str())
            || state.repos.get(&request.root).is_none()
        {
            return Err(stale());
        }
        let (name, comment, active) = lists.metadata(&request.id).ok_or_else(stale)?;
        if request.id == DEFAULT_ID {
            return Err(invalid("The default changelist cannot be deleted."));
        }
        if active || lists.all().len() <= 1 {
            return Err(invalid(
                "Set another changelist active before deleting this one.",
            ));
        }
        let mut assigned = lists.assigned_keys(&request.id);
        if !assigned.iter().all(in_root) {
            return Err(invalid("This changelist contains changes from another repository. Move those changes first."));
        }
        assigned.sort();
        if assigned != request.keys {
            return Err(stale());
        }
        let destination = lists.active_id();
        Ok((
            name.to_owned(),
            comment.map(str::to_owned),
            destination.to_owned(),
            lists.name_of(destination).ok_or_else(stale)?,
        ))
    };
    let shown = {
        let commit = state.commit.lock().await;
        let shown = snapshot(commit.changelists())?;
        validate_changelist_keys(state, &request.keys).await?;
        shown
    };
    let details = std::iter::once(request.root.as_str())
        .chain(
            request
                .keys
                .iter()
                .filter_map(|key| key.split_once('\0').map(|(_, path)| path)),
        )
        .collect::<Vec<_>>()
        .join("\n");
    let props = confirm_props(
        "Delete Changelist",
        &format!(
            "Delete “{}”? Changes will move to “{}”. Files will not be deleted.",
            shown.0, shown.3
        ),
        &[("Delete", false), ("Cancel", true)],
        Some(&details),
    );
    if confirm(props)
        .await?
        .as_ref()
        .and_then(dialog::chosen_button)
        .as_deref()
        != Some("Delete")
    {
        return Ok(false);
    }
    let mut commit = state.commit.lock().await;
    validate_changelist_keys(state, &request.keys).await?;
    if snapshot(commit.changelists())? != shown {
        return Err(stale());
    }
    commit.remove_changelist(&request.id)?;
    Ok(true)
}

async fn move_to_changelist(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let keys = dialog::require_keys(params, "commit.moveToChangelist")?;
    let list_id =
        str_field(params, "listId").ok_or_else(|| invalid("Choose a destination changelist."))?;
    let mut commit = state.commit.lock().await;
    if commit.changelists().name_of(&list_id).is_none() {
        return Err(not_found("The selected changelist no longer exists."));
    }
    validate_changelist_keys(state, &keys).await?;
    commit.move_to_changelist(&keys, &list_id)?;
    Ok(Value::Null)
}

async fn validate_changelist_keys(state: &AppState, keys: &[String]) -> Result<(), RpcError> {
    validate_change_keys(state, keys, false).await
}

async fn validate_change_keys(
    state: &AppState,
    keys: &[String],
    allow_unversioned: bool,
) -> Result<(), RpcError> {
    // A chooser or drag can outlive the selected changes. Recheck each explicit
    // repository once, and reject the entire selection before writing any assignment.
    let roots = keys
        .iter()
        .map(|key| {
            key.split_once('\0')
                .map(|(root, _)| root)
                .ok_or_else(|| invalid("Invalid change key."))
        })
        .collect::<Result<std::collections::HashSet<_>, _>>()?;
    let mut eligible = std::collections::HashSet::new();
    for root in roots {
        let repo = state
            .repos
            .get(root)
            .ok_or_else(|| not_found("The repository is no longer open."))?;
        repo.load_status().await?;
        let status = repo.status();
        eligible.extend(
            status
                .changes
                .iter()
                .filter(|c| c.status != rebased_types::ChangeStatus::Unmerged)
                .map(rebased_core::commit::change_key_of),
        );
        if allow_unversioned {
            eligible.extend(
                status
                    .unversioned
                    .iter()
                    .map(rebased_core::commit::change_key_of),
            );
        }
    }
    if keys.iter().any(|k| !eligible.contains(k)) {
        return Err(invalid(
            "The selected changes are no longer available. Refresh and try again.",
        ));
    }
    Ok(())
}

async fn shelve(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let keys = crate::handlers::dialog::require_keys(params, "commit.shelve")?;
    let view = state.commit.lock().await.build_state().await?;
    let offered = changes_for_keys(&view, &keys);
    if offered.len() != keys.len() {
        return Err(invalid(
            "The selected changes are no longer available. Refresh and try again.",
        ));
    }
    let props = json!({
        "files": to_json(&offered)?,
        "selected": keys,
        "name": "",
        "groupByDirectory": view.settings.group_by_directory,
    });
    let app_handle = app.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let offered = offered.clone();
        async move { shelve_submit(&app.state::<AppState>(), &offered, &payload).await }
    });
    show_dialog(app, &state.dialogs, "commit.shelve", props, Some(methods)).await?;
    Ok(Value::Null)
}

async fn shelve_submit(
    state: &AppState,
    offered: &[Change],
    payload: &Value,
) -> Result<Value, RpcError> {
    let invalid_selection =
        || invalid("Select at least one of the files shown in this Shelve dialog.");
    let stale = || {
        invalid(
            "The selected changes are no longer available or changed type. Refresh and try again.",
        )
    };
    let input = payload
        .get("keys")
        .and_then(Value::as_array)
        .filter(|keys| !keys.is_empty())
        .ok_or_else(invalid_selection)?;
    let mut keys = Vec::with_capacity(input.len());
    let mut shown = Vec::with_capacity(input.len());
    let mut seen = std::collections::HashSet::new();
    let mut roots = std::collections::HashSet::new();
    for value in input {
        let key = value
            .as_str()
            .filter(|key| seen.insert(*key))
            .ok_or_else(invalid_selection)?;
        let row = offered
            .iter()
            .find(|row| rebased_core::commit::change_key_of(row) == key)
            .ok_or_else(invalid_selection)?;
        keys.push(key.to_string());
        shown.push(row);
        roots.insert(row.root.as_str());
    }
    let mut commit = state.commit.lock().await;
    for root in roots {
        let repo = state.repos.get(root).ok_or_else(stale)?;
        repo.refresh_checked().await?;
    }
    let view = commit.build_state().await?;
    let current = changes_for_keys(&view, &keys);
    if current.len() != shown.len()
        || current.iter().zip(shown).any(|(now, then)| {
            now.root != then.root
                || now.path != then.path
                || now.old_path != then.old_path
                || now.status != then.status
                || now.index != then.index
                || now.work_tree != then.work_tree
        })
    {
        return Err(stale());
    }
    let name = str_field(payload, "name").unwrap_or_default();
    commit.shelve_changes(&current, &name, true).await?;
    Ok(Value::Null)
}

async fn unshelve(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let id = require_id(params, "commit.unshelve")?;
    let view = state.commit.lock().await.build_state().await?;
    let shelf = view
        .shelves
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| not_found(format!("shelf not found: {id}")))?;
    let available = shelf
        .files
        .iter()
        .map(|file| file.path.clone())
        .collect::<Vec<_>>();
    let selected = match params.get("paths") {
        Some(paths) => scoped_unshelve_paths(Some(paths), &available)?,
        None => available,
    };
    if selected.is_empty() {
        return Err(invalid("Select at least one shelved file"));
    }
    // A file-scoped entry can narrow further in the dialog, never widen to sibling files.
    let mut dialog_shelf = shelf.clone();
    dialog_shelf
        .files
        .retain(|file| selected.contains(&file.path));
    let props = json!({
        "shelf": to_json(&dialog_shelf)?,
        "selected": selected,
        "changelists": view.changelists.iter().map(|l| l.name.clone()).collect::<Vec<_>>(),
        "changelist": view.changelists.iter().find(|l| l.is_default).map(|l| l.name.as_str()).unwrap_or(""),
    });
    let app_handle = app.clone();
    let review = UnshelveReview::new(shelf, selected, &view);
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let review = review.clone();
        async move { review.submit(&app.state::<AppState>(), &payload).await }
    });
    show_dialog(app, &state.dialogs, "commit.unshelve", props, Some(methods)).await?;
    Ok(Value::Null)
}

#[derive(Clone)]
struct UnshelveReview {
    shelf: ShelfInfo,
    selected: Vec<String>,
    destinations: Vec<(String, String)>,
}

impl UnshelveReview {
    fn new(shelf: &ShelfInfo, selected: Vec<String>, view: &CommitViewState) -> Self {
        Self {
            shelf: shelf.clone(),
            selected,
            destinations: view
                .changelists
                .iter()
                .map(|list| (list.id.clone(), list.name.clone()))
                .collect(),
        }
    }

    async fn submit(&self, state: &AppState, payload: &Value) -> Result<Value, RpcError> {
        let paths = scoped_unshelve_paths(payload.get("paths"), &self.selected)?;
        let list_name = str_field(payload, "changelist")
            .ok_or_else(|| invalid("Select an existing changelist"))?;
        let remove_applied = payload
            .get("removeApplied")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        // The editable combo submits a name. Bind it to exactly one list shown
        // when the dialog opened, not a replacement with the same name.
        let mut matches = self
            .destinations
            .iter()
            .filter(|(_, name)| name == &list_name);
        let Some((destination, _)) = matches.next() else {
            return Err(invalid("Select an existing changelist"));
        };
        let mut commit = state.commit.lock().await;
        let lists = commit.changelists();
        if matches.next().is_some()
            || lists.name_of(destination).as_deref() != Some(list_name.as_str())
            || lists
                .names_except(destination)
                .contains(&list_name.as_str())
        {
            return Err(invalid(
                "The destination changelist changed or is ambiguous. Reopen Unshelve Changes.",
            ));
        }
        if !commit.shelf().list().contains(&self.shelf) {
            return Err(invalid(
                "The shelf changed. Reopen Unshelve Changes and select the files again.",
            ));
        }
        commit
            .unshelve_into_changelist(&self.shelf.id, &paths, remove_applied, destination)
            .await?;
        Ok(Value::Null)
    }
}

fn recycled_shelves(
    commit: &rebased_core::commit::service::CommitService,
    root: &str,
) -> Vec<ShelfInfo> {
    commit
        .shelf()
        .list()
        .into_iter()
        .filter(|shelf| shelf.root == root && shelf.deleted == Some(true))
        .collect()
}

fn shelf_clean_props(root: &str, shown: &[ShelfInfo]) -> Value {
    let details = shown
        .iter()
        .map(|shelf| format!("{} ({})", shelf.name, shelf.id))
        .collect::<Vec<_>>()
        .join("\n");
    let count = shown.len();
    let label = if count == 1 { "shelf" } else { "shelves" };
    let mut props = confirm_props(
        "Clean Shelf",
        &format!("Permanently delete {count} {label} from Recently Deleted in {root}?"),
        &[("Clean", true), ("Cancel", false)],
        Some(&details),
    );
    props["icon"] = json!("warning");
    props
}

async fn clean_shelves(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
) -> Result<Value, RpcError> {
    let root = str_field(params, "root")
        .ok_or_else(|| invalid("Clean Shelf requires an open repository"))?;
    let root = require_open_repo(state, &root)?;
    let shown = recycled_shelves(&*state.commit.lock().await, &root);
    if shown.is_empty() {
        return Ok(Value::Null);
    }
    let props = shelf_clean_props(&root, &shown);
    let app_handle = app.clone();
    let methods = dialog::submit_operation(move |payload| {
        let app = app_handle.clone();
        let root = root.clone();
        let shown = shown.clone();
        async move {
            finish_shelf_clean(&app.state::<AppState>(), &root, &shown, &payload)
                .await
                .map_err(|error| {
                    crate::events::emit_error_toast(&app, "Clean Shelf", error.message.clone());
                    error
                })
        }
    });
    show_dialog(app, &state.dialogs, "confirm", props, Some(methods)).await?;
    Ok(Value::Null)
}

async fn finish_shelf_clean(
    state: &AppState,
    root: &str,
    expected: &[ShelfInfo],
    choice: &Value,
) -> Result<Value, RpcError> {
    if dialog::chosen_button(choice).as_deref() != Some("Clean") || expected.is_empty() {
        return Ok(Value::Null);
    }
    let root = require_open_repo(state, root)?;
    let mut commit = state.commit.lock().await;
    if recycled_shelves(&commit, &root) != expected {
        return Err(invalid("Recently Deleted changed while confirming. Cancel and reopen Clean Shelf to review the current list."));
    }
    commit.clean_shelves(&root)?;
    Ok(Value::Null)
}

async fn rename_shelf(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
) -> Result<Value, RpcError> {
    let id = require_id(params, "commit.renameShelf")?;
    if let Some(name) = params.get("name").filter(|name| !name.is_null()) {
        return submit_shelf_rename(state, &id, None, name).await;
    }
    let current = state
        .commit
        .lock()
        .await
        .shelf()
        .list()
        .into_iter()
        .find(|shelf| shelf.id == id)
        .ok_or_else(|| not_found("The selected shelf no longer exists"))?;
    let props = json!({"label": "", "message": current.name, "shelfRename": true});
    let app_handle = app.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let current = current.clone();
        async move {
            submit_shelf_rename(
                &app.state::<AppState>(),
                &current.id,
                Some(&current),
                &payload["message"],
            )
            .await
        }
    });
    show_dialog(
        app,
        &state.dialogs,
        "log.newCommitMessage",
        props,
        Some(methods),
    )
    .await?;
    Ok(Value::Null)
}

async fn submit_shelf_rename(
    state: &AppState,
    id: &str,
    expected: Option<&ShelfInfo>,
    value: &Value,
) -> Result<Value, RpcError> {
    let name = value
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| invalid("The shelf name cannot be empty"))?;
    let mut commit = state.commit.lock().await;
    let current = commit
        .shelf()
        .list()
        .into_iter()
        .find(|shelf| shelf.id == id)
        .ok_or_else(|| not_found("The selected shelf no longer exists"))?;
    if expected.is_some_and(|expected| &current != expected) {
        return Err(invalid(
            "The shelf changed while the rename dialog was open. Reopen it and try again.",
        ));
    }
    if name != current.name {
        commit.rename_shelf(id, name)?;
    }
    Ok(Value::Null)
}

/// `commit.createPatch` props (`web/src/dialog/dialogs/commit/createPatchDialog.tsx`):
/// every file carries its change key and the tree grouping follows the
/// Commit settings; the encoding defaults to the `<select>` value `utf8`.
pub fn create_patch_props(view: &CommitViewState, keys: &[String]) -> Value {
    let files = changes_for_keys(view, keys);
    json!({
        "files": change_rows(&files),
        "selected": keys,
        "path": "",
        "basePath": "",
        "toClipboard": false,
        "reverse": false,
        "encoding": "utf8",
        "groupByDirectory": view.settings.group_by_directory,
    })
}

/// File name suggested to the native Save dialog: `browseFile` receives the
/// current path as a bare string (`{ path }` is accepted as well).
pub fn browse_suggested_name(params: &Value) -> Option<String> {
    let raw = match params {
        Value::String(value) => value.trim().to_string(),
        Value::Object(_) => str_field(params, "path")
            .or_else(|| str_field(params, "name"))
            .unwrap_or_default(),
        _ => String::new(),
    };
    let name = raw.rsplit('/').next().unwrap_or(&raw).trim().to_string();
    if name.is_empty() || name == "-" {
        None
    } else {
        Some(name)
    }
}

/// `browseFile`: native Save dialog, `null` when cancelled.
async fn browse_file(app: &AppHandle, params: &Value) -> Result<Value, RpcError> {
    let suggested = browse_suggested_name(params);
    let dialog_app = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        let dialog = dialog_app.dialog().file();
        let dialog = match suggested {
            Some(name) => dialog.set_file_name(name),
            None => dialog,
        };
        dialog.blocking_save_file()
    })
    .await
    .map_err(|e| RpcError::new("unknown", format!("save dialog task failed: {e}")))?;
    let Some(file) = picked else {
        return Ok(Value::Null);
    };
    let path = file
        .into_path()
        .map_err(|e| invalid(format!("chosen path is not accessible: {e}")))?;
    Ok(Value::String(path.to_string_lossy().into_owned()))
}

/// `browseDir`: native folder picker, `null` when cancelled.
async fn browse_dir(app: &AppHandle) -> Result<Value, RpcError> {
    let dialog_app = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        dialog_app.dialog().file().blocking_pick_folder()
    })
    .await
    .map_err(|e| RpcError::new("unknown", format!("folder picker task failed: {e}")))?;
    let Some(folder) = picked else {
        return Ok(Value::Null);
    };
    let path = folder
        .into_path()
        .map_err(|e| invalid(format!("chosen path is not accessible: {e}")))?;
    Ok(Value::String(path.to_string_lossy().into_owned()))
}

async fn create_patch(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
) -> Result<Value, RpcError> {
    let keys = crate::handlers::dialog::require_keys(params, "commit.createPatch")?;
    let view = state.commit.lock().await.build_state().await?;
    let offered = changes_for_keys(&view, &keys);
    if offered.len() != keys.len() {
        return Err(invalid(
            "The selected changes are no longer available. Refresh and reopen Create Patch.",
        ));
    }
    let props = create_patch_props(&view, &keys);
    let app_handle = app.clone();
    let methods: DialogMethods = Arc::new(move |_dialog_id, method, payload| {
        let app = app_handle.clone();
        let offered = offered.clone();
        Box::pin(async move {
            match method.as_str() {
                "browseFile" => Ok(DialogStep::Reply(browse_file(&app, &payload).await?)),
                "browseDir" => Ok(DialogStep::Reply(browse_dir(&app).await?)),
                "submit" => {
                    submit_local_patch(&app.state::<AppState>(), &offered, &payload, |patch| {
                        write_clipboard(&app, patch)
                    })
                    .await?;
                    Ok(DialogStep::Resolve(Value::Null))
                }
                _ => Ok(DialogStep::KeepOpen),
            }
        })
    });
    show_dialog(
        app,
        &state.dialogs,
        "commit.createPatch",
        props,
        Some(methods),
    )
    .await?;
    Ok(Value::Null)
}

async fn submit_local_patch(
    state: &AppState,
    offered: &[Change],
    payload: &Value,
    write_text: impl FnOnce(&str) -> Result<(), RpcError>,
) -> Result<(), RpcError> {
    let invalid_selection = || invalid("Select at least one of the files shown in Create Patch.");
    let stale = || {
        invalid("Selected changes disappeared or changed shape. Refresh and reopen Create Patch.")
    };
    let input = payload
        .get("keys")
        .and_then(Value::as_array)
        .filter(|keys| !keys.is_empty())
        .ok_or_else(invalid_selection)?;
    let mut keys = Vec::with_capacity(input.len());
    let mut shown = Vec::with_capacity(input.len());
    let mut seen = std::collections::HashSet::new();
    let mut roots = std::collections::HashSet::new();
    for item in input {
        let key = item
            .as_str()
            .filter(|key| seen.insert(*key))
            .ok_or_else(invalid_selection)?;
        let row = offered
            .iter()
            .find(|row| rebased_core::commit::change_key_of(row) == key)
            .ok_or_else(invalid_selection)?;
        keys.push(key.to_owned());
        shown.push(row);
        roots.insert(row.root.as_str());
    }
    let to_clipboard = payload
        .get("toClipboard")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid("Choose whether to export the patch to a file or the clipboard."))?;
    let path = if to_clipboard {
        None
    } else {
        Some(
            str_field(payload, "path")
                .ok_or_else(|| invalid("Choose a file destination for the patch."))?,
        )
    };
    let base = str_field(payload, "basePath").map(PathBuf::from);
    let base = match base {
        Some(path) if path.is_absolute() => Some(
            path.canonicalize()
                .ok()
                .filter(|p| p.is_dir())
                .ok_or_else(|| invalid("Choose an existing base directory."))?,
        ),
        Some(_) => return Err(invalid("Choose an absolute base directory.")),
        None => None,
    };
    if base.is_none() && roots.len() > 1 {
        return Err(invalid(
            "Choose a common base directory when exporting changes from multiple repositories.",
        ));
    }
    if let Some(base) = &base {
        if roots.iter().any(|root| !Path::new(root).starts_with(base)) {
            return Err(invalid(
                "The base directory must contain every selected repository.",
            ));
        }
    }
    let reverse = bool_field(payload, "reverse");
    let mut commit = state.commit.lock().await;
    for root in roots {
        state
            .repos
            .get(root)
            .ok_or_else(stale)?
            .refresh_checked()
            .await?;
    }
    let view = commit.build_state().await?;
    let confirmed = changes_for_keys(&view, &keys);
    if confirmed.len() != shown.len()
        || confirmed.iter().zip(shown).any(|(current, original)| {
            current.root != original.root
                || current.path != original.path
                || current.old_path != original.old_path
                || current.status != original.status
        })
    {
        return Err(stale());
    }
    let patch = commit
        .create_confirmed_patch(&confirmed, reverse, base.as_deref())
        .await?;
    drop(commit);
    if patch.is_empty() {
        return Err(invalid("There is no patch for the selected files."));
    }
    match path {
        Some(path) => {
            let protected = opened_patch_metadata_dirs(state).await?;
            write_patch_file(
                Path::new(&path),
                &patch,
                payload.get("encoding"),
                &protected,
            )
        }
        None => write_text(&patch),
    }
}

async fn opened_patch_metadata_dirs(state: &AppState) -> Result<Vec<PathBuf>, RpcError> {
    let unverifiable = || {
        invalid("Could not verify Git metadata directories for the open repositories. Refresh or close unavailable repositories and try again.")
    };
    let canonical_dir = |path: &Path| path.canonicalize().ok().filter(|path| path.is_dir());
    let mut protected = Vec::new();
    for repo in state.repos.repositories() {
        let output = state
            .executor
            .run_with(
                Some(repo.root()),
                &[
                    "rev-parse",
                    "--show-toplevel",
                    "--absolute-git-dir",
                    "--git-common-dir",
                ],
                rebased_core::exec::ExecOptions {
                    quiet: true,
                    ..Default::default()
                },
            )
            .await
            .map_err(|_| unverifiable())?;
        let raw = std::str::from_utf8(&output.stdout).map_err(|_| unverifiable())?;
        let actual: Vec<_> = raw
            .strip_suffix('\n')
            .ok_or_else(unverifiable)?
            .split('\n')
            .collect();
        let [root, git, common] = actual.as_slice() else {
            return Err(unverifiable());
        };
        if !Path::new(root).is_absolute() || !Path::new(git).is_absolute() || common.is_empty() {
            return Err(unverifiable());
        }
        let live_root = canonical_dir(Path::new(root)).ok_or_else(unverifiable)?;
        let live_git = canonical_dir(Path::new(git)).ok_or_else(unverifiable)?;
        let live_common = canonical_dir(&live_root.join(common)).ok_or_else(unverifiable)?;
        if live_root != repo.root()
            || canonical_dir(repo.git_dir()).as_ref() != Some(&live_git)
            || canonical_dir(repo.common_dir()).as_ref() != Some(&live_common)
        {
            return Err(unverifiable());
        }
        protected.extend([live_git, live_common]);
    }
    Ok(protected)
}

fn write_patch_file(
    path: &Path,
    patch: &str,
    encoding: Option<&Value>,
    protected: &[PathBuf],
) -> Result<(), RpcError> {
    use std::io::Write;
    if !path.is_absolute() || is_git_metadata_path(&path.to_string_lossy()) {
        return Err(invalid(
            "Choose an absolute patch filename outside Git metadata.",
        ));
    }
    let parent = path
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .filter(|parent| parent.is_dir())
        .ok_or_else(|| invalid("The patch destination folder is not available."))?;
    if is_git_metadata_path(&parent.to_string_lossy())
        || protected.iter().any(|dir| parent.starts_with(dir))
    {
        return Err(invalid("Choose a patch filename outside Git metadata."));
    }
    let leaf = path
        .file_name()
        .ok_or_else(|| invalid("Choose a filename for the patch."))?;
    let target = parent.join(leaf);
    let bytes = encode_patch(patch, encoding)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                invalid("The patch destination already exists. Choose a new filename.")
            } else {
                invalid(format!("Cannot create the patch file: {error}"))
            }
        })?;
    file.write_all(&bytes)
        .map_err(|error| invalid(format!("Cannot write the patch file: {error}")))
}

fn encode_patch(patch: &str, encoding: Option<&Value>) -> Result<Vec<u8>, RpcError> {
    let encoding = match encoding {
        Some(value) => value
            .as_str()
            .ok_or_else(|| invalid("Invalid patch encoding"))?,
        None => "utf8",
    };
    let bytes = match encoding {
        "utf8" => patch.as_bytes().to_vec(),
        "ascii" if patch.is_ascii() => patch.as_bytes().to_vec(),
        "ascii" => {
            return Err(invalid(
                "The patch contains characters that US-ASCII cannot represent",
            ))
        }
        _ => {
            return Err(invalid(
                "Unsupported patch encoding. Choose UTF-8 or US-ASCII.",
            ))
        }
    };
    Ok(bytes)
}

// Bind both sides of the picker to the explicit Shelf target. A repository
// switch cannot redirect the import, and reopening the same path is a new instance.
async fn import_patches<F>(
    state: &AppState,
    params: &Value,
    pick: impl FnOnce(String) -> F,
) -> Result<bool, RpcError>
where
    F: std::future::Future<Output = Result<Option<Vec<tauri_plugin_dialog::FilePath>>, RpcError>>,
{
    let stale = || invalid("The repository changed. Reopen Import Patches and try again.");
    let root = params["root"]
        .as_str()
        .filter(|r| !r.trim().is_empty())
        .ok_or_else(stale)?;
    let repo = state
        .repos
        .get(root)
        .filter(|r| r.root().to_str() == Some(root))
        .ok_or_else(stale)?;
    let Some(files) = pick(root.to_owned()).await? else {
        return Ok(false);
    };
    if files.is_empty() {
        return Ok(false);
    }
    let paths = files
        .into_iter()
        .map(|file| {
            file.into_path()
                .ok()
                .filter(|p| p.is_absolute() && p.is_file())
                .ok_or_else(|| invalid("Select readable local patch files."))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut commit = state.commit.lock().await;
    if !state
        .repos
        .get(root)
        .is_some_and(|live| Arc::ptr_eq(&repo, &live))
    {
        return Err(stale());
    }
    commit.import_patches(root, &paths, None).await?;
    Ok(true)
}

// ---------------------------------------------------------------- stash

fn stash_changes_props(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let explicit_root = match params {
        Value::Null => None,
        Value::Object(values) => match values.get("root") {
            None | Some(Value::Null) => None,
            Some(Value::String(root)) if !root.trim().is_empty() => Some(root.clone()),
            _ => return Err(invalid("A valid repository root is required")),
        },
        _ => return Err(invalid("Invalid stash request")),
    };
    let (root, _) = crate::handlers::require_repo(state, explicit_root)?;
    let repos: Vec<Value> = state
        .repos
        .repo_summaries()
        .iter()
        .map(|s| json!({ "root": s.root, "name": s.name, "branch": s.active_branch }))
        .collect();
    Ok(json!({ "repos": repos, "root": root }))
}

async fn stash_changes(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
) -> Result<Value, RpcError> {
    let props = stash_changes_props(state, params)?;
    let app_handle = app.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        async move {
            let root = str_field(&payload, "root")
                .ok_or_else(|| invalid("commit.stashChanges requires a repository"))?;
            let options = StashPushOptions {
                message: str_field(&payload, "message"),
                keep_index: bool_field(&payload, "keepIndex"),
                include_untracked: bool_field(&payload, "includeUntracked"),
            };
            app.state::<AppState>()
                .commit
                .lock()
                .await
                .stash_push(&root, &options)
                .await?;
            Ok(Value::Null)
        }
    });
    show_dialog(app, &state.dialogs, "commit.stash", props, Some(methods)).await?;
    Ok(Value::Null)
}

/// Stashes of one repository (`list` of the Unstash dialog), as `Stash[]`.
pub async fn stash_list(state: &AppState, root: &str) -> Result<Value, RpcError> {
    let repo = state
        .repos
        .get(root)
        .ok_or_else(|| not_found(format!("repository is not open: {root}")))?;
    repo.refresh().await?;
    to_json(&repo.stashes())
}

struct StashDeletePlan {
    root: String,
    before: Vec<rebased_types::Stash>,
    reference: Option<String>,
    props: Value,
}

async fn prepare_stash_delete(
    state: &AppState,
    root: &str,
    requested_hash: Option<&str>,
) -> Result<StashDeletePlan, RpcError> {
    if requested_hash.is_some_and(|hash| {
        !matches!(hash.len(), 40 | 64) || !hash.bytes().all(|b| b.is_ascii_hexdigit())
    }) {
        return Err(invalid(
            "Select a stash by its full commit hash, not its changing position",
        ));
    }
    let root = require_open_repo(state, root)?;
    let repo = state
        .repos
        .get(&root)
        .ok_or_else(|| not_found("repository is not open"))?;
    repo.refresh_checked().await?;
    let before = repo.stashes();
    let selected: Vec<_> = before
        .iter()
        .filter(|stash| requested_hash.is_none_or(|hash| stash.hash == hash))
        .collect();
    if selected.is_empty() {
        return Err(not_found("stash is no longer available"));
    }
    if requested_hash.is_some() && selected.len() != 1 {
        return Err(invalid(
            "The same stash commit appears more than once; deletion is ambiguous",
        ));
    }
    let reference = requested_hash.map(|_| selected[0].ref_name.clone());
    let details = selected
        .iter()
        .map(|stash| format!("{}: {} ({})", stash.ref_name, stash.message, stash.hash))
        .collect::<Vec<_>>()
        .join("\n");
    let props = confirm_props(
        "Delete Stashes",
        &format!(
            "Permanently delete {} stash(es) from {}?",
            selected.len(),
            root
        ),
        &[("Delete", true), ("Cancel", false)],
        Some(&details),
    );
    Ok(StashDeletePlan {
        root,
        before,
        reference,
        props,
    })
}

async fn finish_stash_delete(
    state: &AppState,
    plan: &StashDeletePlan,
    button: Option<&Value>,
) -> Result<bool, RpcError> {
    if button.and_then(dialog::chosen_button).as_deref() != Some("Delete") {
        return Ok(false);
    }
    // Serialize the final snapshot probe and mutation against other app
    // stash operations, rather than awaiting the Commit lock after checking.
    let commit = state.commit.lock().await;
    let repo = state
        .repos
        .get(&plan.root)
        .ok_or_else(|| not_found("repository is not open"))?;
    repo.refresh_checked().await?;
    let after = repo.stashes();
    if plan
        .before
        .iter()
        .map(|s| (&s.ref_name, &s.hash))
        .ne(after.iter().map(|s| (&s.ref_name, &s.hash)))
    {
        return Err(invalid(
            "Stashes changed while confirming; review them and try again",
        ));
    }
    // Git exposes only an ordinal for a single stash drop; the immediately
    // preceding full ref/OID comparison protects against a stale confirmation.
    if let Some(reference) = &plan.reference {
        commit.stash_drop(&plan.root, reference).await?;
    } else {
        commit.stash_clear(&plan.root).await?;
    }
    Ok(true)
}

async fn confirmed_stash_delete(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    reference: Option<&str>,
) -> Result<bool, RpcError> {
    let plan = prepare_stash_delete(state, root, reference).await?;
    let button = show_dialog(app, &state.dialogs, "confirm", plan.props.clone(), None).await?;
    finish_stash_delete(state, &plan, button.as_ref()).await
}

fn report_stash_delete_error(app: &AppHandle, error: RpcError) -> RpcError {
    crate::events::emit_error_toast(app, "Delete Stashes", error.message.clone());
    error
}

/// `drop`: drops one stash and returns the refreshed stash list.
#[cfg(test)]
async fn stash_drop_and_list(
    state: &AppState,
    root: &str,
    ref_name: &str,
) -> Result<Value, RpcError> {
    state.commit.lock().await.stash_drop(root, ref_name).await?;
    stash_list(state, root).await
}

/// `clear`: drops every stash of the repository (`[]` comes back).
#[cfg(test)]
async fn stash_clear_all(state: &AppState, root: &str) -> Result<Value, RpcError> {
    state.commit.lock().await.stash_clear(root).await?;
    Ok(json!([]))
}

/// Load a View target by its full object ID in the explicitly opened repository.
async fn unstash_view_files(
    state: &AppState,
    root: &str,
    hash: &str,
) -> Result<Vec<StashFile>, RpcError> {
    require_stash_oid(hash)?;
    let root = require_open_repo(state, root)?;
    let commit = state.commit.lock().await;
    let repo = state
        .repos
        .get(&root)
        .ok_or_else(|| not_found("repository is not open"))?;
    // Only the reflog is relevant. A read-only stash action must not
    // refresh the index or rely on the last background refresh.
    repo.load_stashes().await?;
    if !repo.stashes().iter().any(|stash| stash.hash == hash) {
        return Err(not_found(
            "The selected stash is no longer available in this repository",
        ));
    }
    Ok(commit.stash_files(&root, hash).await?)
}

/// `view`: the stash's files, plus a diff window of the first one.
pub async fn stash_view(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    hash: &str,
) -> Result<Value, RpcError> {
    let files = unstash_view_files(state, root, hash).await?;
    if let Some(request) = stash_view_request(root, &files)? {
        windows::open_diff_window(app, &request)?;
    }
    to_json(&files)
}

/// Diff request of the first file of a stash (`view`).
pub fn stash_view_request(
    root: &str,
    files: &[StashFile],
) -> Result<Option<DiffWindowRequest>, RpcError> {
    files
        .first()
        .map(|file| stash_file_diff_request(root, file, None))
        .transpose()
}

fn require_stash_oid(hash: &str) -> Result<(), RpcError> {
    if !matches!(hash.len(), 40 | 64) || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid(
            "Select a stash by its full commit hash, not its changing position",
        ));
    }
    Ok(())
}

fn unique_stash_row<'a>(
    stashes: &'a [rebased_types::Stash],
    hash: &str,
) -> Result<&'a rebased_types::Stash, RpcError> {
    let mut selected = stashes.iter().filter(|item| item.hash == hash);
    let row = selected
        .next()
        .ok_or_else(|| not_found("The selected stash is no longer available in this repository"))?;
    if selected.next().is_some() {
        return Err(invalid(
            "The same stash commit appears more than once; the selection is ambiguous",
        ));
    }
    Ok(row)
}

/// Apply a selected immutable commit, never a reflog index.
async fn apply_stash_row(
    state: &AppState,
    root: &str,
    hash: &str,
    pop: bool,
    reinstate_index: bool,
) -> Result<StashApplyOutcome, RpcError> {
    require_stash_oid(hash)?;
    let root = require_open_repo(state, root)?;
    let commit = state.commit.lock().await;
    let repo = state
        .repos
        .get(&root)
        .ok_or_else(|| not_found("repository is not open"))?;
    repo.refresh_checked().await?;
    let before = repo.stashes();
    let row = unique_stash_row(&before, hash)?;

    // `git stash apply` accepts an OID; `git stash pop` requires a mutable
    // reflog selector. Apply the exact object before considering deletion.
    let outcome = commit
        .stash_apply(&root, hash, false, reinstate_index)
        .await?;
    if !pop || !outcome.ok {
        return Ok(outcome);
    }
    Ok(finish_applied_stash_pop(&commit, &repo, &root, &before, &row.ref_name, outcome).await)
}

/// Once Git has applied changes, only drop from the unchanged recorded stack.
async fn drop_applied_stash(
    commit: &rebased_core::commit::service::CommitService,
    repo: &rebased_core::repo::Repository,
    root: &str,
    before: &[rebased_types::Stash],
    reference: &str,
) -> Result<(), RpcError> {
    repo.refresh_checked().await?;
    let after = repo.stashes();
    if before
        .iter()
        .map(|stash| (&stash.ref_name, &stash.hash))
        .ne(after.iter().map(|stash| (&stash.ref_name, &stash.hash)))
    {
        return Err(invalid("The stash list changed during the operation"));
    }
    commit.stash_drop(root, reference).await?;
    Ok(())
}

/// Finish only the drop portion of an already successful Apply. Never retry
/// Apply after this point, even when the stack changed or Git refused Drop.
async fn finish_applied_stash_pop(
    commit: &rebased_core::commit::service::CommitService,
    repo: &rebased_core::repo::Repository,
    root: &str,
    before: &[rebased_types::Stash],
    reference: &str,
    outcome: StashApplyOutcome,
) -> StashApplyOutcome {
    let finish = drop_applied_stash(commit, repo, root, before, reference).await;
    match finish {
        Ok(()) => outcome,
        Err(error) => StashApplyOutcome {
            ok: false,
            conflicts: false,
            error: Some(format!(
                "Changes were applied, but this operation did not remove the stash. Do not retry Pop; review the changes and use Drop if needed. {}",
                error.message
            )),
        },
    }
}

/// Git's Branch with an OID creates/restores exactly that stash but leaves the
/// reflog entry intact. Remove it only after successful Git Branch and recheck.
async fn branch_stash_row(
    state: &AppState,
    root: &str,
    hash: &str,
    branch: &str,
) -> Result<(), RpcError> {
    require_stash_oid(hash)?;
    let root = require_open_repo(state, root)?;
    let commit = state.commit.lock().await;
    let repo = state
        .repos
        .get(&root)
        .ok_or_else(|| not_found("repository is not open"))?;
    repo.refresh_checked().await?;
    let before = repo.stashes();
    let row = unique_stash_row(&before, hash)?;
    commit
        .stash_branch(&root, branch, hash)
        .await
        .map_err(|error| match error {
            rebased_core::error::CoreError::Invalid(message) => invalid(message),
            error => invalid(format!(
                "Git could not complete Branch. The stash was not removed. Check the current branch and working tree before trying again. {error}"
            )),
        })?;
    drop_applied_stash(&commit, &repo, &root, &before, &row.ref_name)
        .await
        .map_err(|error| {
            invalid(format!(
                "The branch was created and changes were applied, but this operation did not remove the stash. Do not retry Branch; review the changes and use Drop if needed. {}",
                error.message
            ))
        })
}

fn require_stash_applied(outcome: &StashApplyOutcome) -> Result<(), RpcError> {
    if outcome.ok {
        return Ok(());
    }
    let message = if outcome.conflicts {
        "Applying the stash caused conflicts. Resolve them before retrying. The stash was kept."
    } else {
        outcome
            .error
            .as_deref()
            .filter(|error| !error.trim().is_empty())
            .unwrap_or("Git could not apply the stash.")
    };
    Err(invalid(message))
}

async fn unstash_open_props(state: &AppState, root: &str, hash: &str) -> Result<Value, RpcError> {
    require_stash_oid(hash)?;
    let root = require_open_repo(state, root)?;
    let mut commit = state.commit.lock().await;
    let view = commit.build_state().await?;
    let repos: Vec<Value> = view
        .repos
        .iter()
        .map(|r| json!({ "root": r.root, "name": r.name, "branch": r.branch }))
        .collect();
    let repo = state
        .repos
        .get(&root)
        .ok_or_else(|| not_found("repository is not open"))?;
    repo.refresh_checked().await?;
    let stashes = repo.stashes();
    unique_stash_row(&stashes, hash)?;
    Ok(json!({ "repos": repos, "root": root, "hash": hash, "stashes": stashes }))
}

async fn submit_unstash(state: &AppState, payload: &Value) -> Result<(), RpcError> {
    let root = str_field(payload, "root")
        .ok_or_else(|| invalid("commit.unstash requires a repository"))?;
    let hash =
        str_field(payload, "ref").ok_or_else(|| invalid("commit.unstash requires a stash hash"))?;
    if let Some(branch) = str_field(payload, "branch") {
        return branch_stash_row(state, &root, &hash, &branch).await;
    }
    let outcome = apply_stash_row(
        state,
        &root,
        &hash,
        bool_field(payload, "pop"),
        bool_field(payload, "reinstateIndex"),
    )
    .await?;
    require_stash_applied(&outcome)
}

async fn unstash_as(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let root =
        str_field(params, "root").ok_or_else(|| invalid("commit.unstashAs requires a root"))?;
    // The shared command DTO calls this field ref; this entry accepts only a full OID.
    let hash = str_field(params, "ref")
        .ok_or_else(|| invalid("commit.unstashAs requires a stash hash"))?;
    let props = unstash_open_props(state, &root, &hash).await?;
    let app_handle = app.clone();
    let methods: DialogMethods = Arc::new(move |_dialog_id, method, payload| {
        let app = app_handle.clone();
        Box::pin(async move {
            let state = app.state::<AppState>();
            match method.as_str() {
                // The stash table reloads through the dialog scope.
                "list" => {
                    let root = str_field(&payload, "root")
                        .ok_or_else(|| invalid("list requires a repository"))?;
                    let root = require_open_repo(&state, &root)?;
                    Ok(DialogStep::Reply(stash_list(&state, &root).await?))
                }
                "drop" => {
                    let root = str_field(&payload, "root")
                        .ok_or_else(|| invalid("drop requires a repository"))?;
                    let root = require_open_repo(&state, &root)?;
                    let hash = str_field(&payload, "ref")
                        .ok_or_else(|| invalid("drop requires a stash hash"))?;
                    confirmed_stash_delete(&app, &state, &root, Some(&hash)).await?;
                    Ok(DialogStep::Reply(stash_list(&state, &root).await?))
                }
                "clear" => {
                    let root = str_field(&payload, "root")
                        .ok_or_else(|| invalid("clear requires a repository"))?;
                    let root = require_open_repo(&state, &root)?;
                    confirmed_stash_delete(&app, &state, &root, None).await?;
                    Ok(DialogStep::Reply(stash_list(&state, &root).await?))
                }
                "view" => {
                    let root = str_field(&payload, "root")
                        .ok_or_else(|| invalid("view requires a repository"))?;
                    let root = require_open_repo(&state, &root)?;
                    let hash = str_field(&payload, "hash")
                        .ok_or_else(|| invalid("view requires a stash hash"))?;
                    Ok(DialogStep::Reply(
                        stash_view(&app, &state, &root, &hash).await?,
                    ))
                }
                "submit" => {
                    submit_unstash(&state, &payload).await?;
                    Ok(DialogStep::Resolve(Value::Null))
                }
                _ => Ok(DialogStep::KeepOpen),
            }
        })
    });
    show_dialog(app, &state.dialogs, "commit.unstash", props, Some(methods)).await?;
    Ok(Value::Null)
}

/// Before/after revisions of `commit.stashDiff`:
/// `withLocal == "before"` compares the stash's left side with the working
/// tree, `withLocal == "after"` its right side; otherwise both sides come
/// from the stash entry.
pub fn stash_diff_revisions(
    file: &StashFile,
    with_local: Option<&str>,
) -> Result<(String, String), RpcError> {
    if file.left.trim().is_empty() || file.right.trim().is_empty() {
        return Err(invalid(
            "The stash does not contain both verified comparison revisions",
        ));
    }
    match with_local {
        Some("before") => Ok((file.left.clone(), "WORKTREE".to_string())),
        Some("after") => Ok((file.right.clone(), "WORKTREE".to_string())),
        None => Ok((file.left.clone(), file.right.clone())),
        Some(_) => Err(invalid("Unknown stash comparison side")),
    }
}

fn stash_file_diff_request(
    root: &str,
    file: &StashFile,
    with_local: Option<&str>,
) -> Result<DiffWindowRequest, RpcError> {
    use rebased_types::ChangeStatus::{Copied, Renamed};
    // The standalone viewer sends one path for both sides. The after
    // snapshot and local file can share the new path; other rename/copy
    // comparisons must not masquerade as an addition from a missing path.
    if (file.old_path.is_some() || matches!(file.status, Copied | Renamed))
        && with_local != Some("after")
    {
        return Err(invalid(
            "This stash comparison needs separate old and new paths",
        ));
    }
    let (before, after) = stash_diff_revisions(file, with_local)?;
    Ok(DiffWindowRequest::diff(root, &file.path, &before, &after))
}

async fn stash_diff(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let result = stash_diff_request(state, params)
        .await
        .and_then(|request| windows::open_diff_window(app, &request));
    if let Err(error) = result {
        crate::events::emit_error_toast(app, "Stash", error.message.clone());
        return Err(error);
    }
    Ok(Value::Null)
}

async fn stash_diff_request(
    state: &AppState,
    params: &Value,
) -> Result<DiffWindowRequest, RpcError> {
    let file: StashFile = serde_json::from_value(
        params
            .get("file")
            .cloned()
            .ok_or_else(|| invalid("commit.stashDiff requires a file"))?,
    )
    .map_err(|e| invalid(format!("invalid stash file: {e}")))?;
    let root = require_open_repo(state, &file.root)?;
    let path = crate::handlers::validate_repo_content_path(&root, &file.path)?;
    let with_local = str_field(params, "withLocal");
    let request = stash_file_diff_request(&root, &file, with_local.as_deref())?;
    if with_local.as_deref() == Some("after") {
        // A dropped stash can still resolve as a dangling Git object. Require
        // the current row and exact file, including the -u third-parent case.
        let hash = file.right.strip_suffix("^3").unwrap_or(&file.right);
        if !unstash_view_files(state, &root, hash)
            .await?
            .contains(&file)
        {
            return Err(invalid("The selected file is not in this stash."));
        }
    }
    let local_exists = if with_local.is_some() {
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => true,
            Ok(_) => {
                return Err(invalid(
                    "The selected stash path is not a regular local file",
                ))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => {
                return Err(invalid(format!(
                    "Cannot inspect the local stash path: {error}"
                )))
            }
        }
    } else {
        false
    };
    // The tree-to-worktree Git diff omits untracked files. Never present
    // one as a deletion when there is actually a same-name file on disk.
    if local_exists {
        let index = state
            .executor
            .run(
                Some(Path::new(&root)),
                &["--literal-pathspecs", "ls-files", "-z", "--", &file.path],
            )
            .await?;
        if !index
            .stdout
            .split(|byte| *byte == 0)
            .any(|path| path == file.path.as_bytes())
        {
            return Err(invalid(
                "This local file is untracked; the stash comparison cannot display it",
            ));
        }
    }
    Ok(request)
}

// ---------------------------------------------------------------- shelf diffs

async fn shelf_diff(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
    with_local: bool,
) -> Result<Value, RpcError> {
    let result = shelf_diff_request(state, params, with_local)
        .await
        .and_then(|request| windows::open_diff_window(app, &request));
    if let Err(error) = result {
        crate::events::emit_error_toast(app, "Shelf", error.message.clone());
        return Err(error);
    }
    Ok(Value::Null)
}

async fn shelf_diff_request(
    state: &AppState,
    params: &Value,
    with_local: bool,
) -> Result<DiffWindowRequest, RpcError> {
    let id = require_id(params, "commit.shelfDiff")?;
    let path = params["path"]
        .as_str()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| invalid("commit.shelfDiff requires a path"))?;
    let view = state.commit.lock().await.build_state().await?;
    let shelf = view
        .shelves
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| not_found(format!("shelf not found: {id}")))?;
    let file = shelf
        .files
        .iter()
        .find(|f| f.path == path)
        .ok_or_else(|| not_found(format!("shelf {id} has no file {path}")))?;
    let (root, absolute) = crate::handlers::checked_repo_path(state, &shelf.root, path)?;
    let stored = file
        .new_blob
        .as_deref()
        .ok_or_else(|| invalid("This shelf has no stored content for the selected file."))?;
    let stored = shelf_blob_revision(state, &root, stored).await?;
    if with_local {
        if !absolute.is_file() {
            return Err(not_found(format!("Local file not found: {path}")));
        }
        // Both sides are at the post-rename path. The old name belongs only to Show Diff.
        return Ok(DiffWindowRequest::diff(&root, path, &stored, "WORKTREE"));
    }
    let base = file
        .old_blob
        .as_deref()
        .ok_or_else(|| invalid("This shelved file has no previous revision (added file)."))?;
    let base = shelf_blob_revision(state, &root, base).await?;
    let mut request = DiffWindowRequest::diff(&root, path, &base, &stored);
    request.old_path = file.old_path.clone();
    Ok(request)
}

/// Raw patch records can contain abbreviated object names. Resolve in the owning
/// repository, not as a ref or rev expression supplied by an imported patch.
async fn shelf_blob_revision(state: &AppState, root: &str, oid: &str) -> Result<String, RpcError> {
    if !(4..=64).contains(&oid.len()) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("Invalid shelf blob ID"));
    }
    let result = state
        .executor
        .run(
            Some(Path::new(root)),
            &["rev-parse", &format!("--disambiguate={oid}")],
        )
        .await?;
    let full = result.stdout_utf8();
    let full = full.trim_end();
    if !matches!(full.len(), 40 | 64) || !full.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(not_found(
            "The shelf blob is missing or ambiguous in this repository.",
        ));
    }
    Ok(format!("{full}^{{blob}}"))
}

struct ShelfPatchExport {
    name: String,
    root: String,
    files: Vec<rebased_types::ShelfFileInfo>,
    sections: Vec<(String, String)>,
}

fn shelf_export_paths(value: Option<&Value>, allowed: &[String]) -> Result<Vec<String>, RpcError> {
    let paths: Vec<String> = value
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .ok_or_else(|| invalid("Select at least one file from the shelf patch"))?;
    if paths.is_empty()
        || paths
            .iter()
            .enumerate()
            .any(|(i, path)| !allowed.contains(path) || paths[..i].contains(path))
    {
        return Err(invalid(
            "The patch may contain only files in the selected shelf scope",
        ));
    }
    Ok(paths)
}

impl ShelfPatchExport {
    fn paths(&self) -> Vec<String> {
        self.files.iter().map(|file| file.path.clone()).collect()
    }

    fn text(&self, keys: &[String]) -> String {
        self.sections
            .iter()
            .filter(|(path, _)| keys.contains(path))
            .map(|(_, text)| text.as_str())
            .collect()
    }

    fn props(&self) -> Value {
        let files: Vec<_> = self
            .files
            .iter()
            .map(|file| {
                let mut change = json!(file);
                change["key"] = json!(file.path);
                change
            })
            .collect();
        json!({
            "files": files, "selected": self.paths(), "path": "", "basePath": "",
            "toClipboard": false, "reverse": false, "encoding": "utf8",
            "groupByDirectory": true, "shelfScope": true,
            "rootLabel": format!("{} · {}", self.name, self.root),
        })
    }
}

async fn capture_shelf_patch_export(
    state: &AppState,
    params: &Value,
) -> Result<ShelfPatchExport, RpcError> {
    let id = require_id(params, "commit.shelfCreatePatch")?;
    let (shelf, text) = state.commit.lock().await.shelf_patch_snapshot(&id)?;
    let allowed: Vec<_> = shelf.files.iter().map(|file| file.path.clone()).collect();
    // The published optional/nullable field means no subset when absent or
    // null. An actual list must be valid and nonempty; never widen it.
    let paths = match params.get("paths").filter(|value| !value.is_null()) {
        Some(value) => shelf_export_paths(Some(value), &allowed)?,
        None if !allowed.is_empty() => allowed.clone(),
        None => return Err(invalid("The selected shelf has no files")),
    };
    let mut sections = scoped_shelf_patch_sections(&state.executor, &text).await?;
    if allowed.len() != sections.len()
        || allowed
            .iter()
            .any(|path| sections.iter().filter(|(key, _)| key == path).count() != 1)
    {
        return Err(invalid(
            "The shelf patch no longer matches its recorded files",
        ));
    }
    sections.retain(|(path, _)| paths.contains(path));
    let files = shelf
        .files
        .into_iter()
        .filter(|file| paths.contains(&file.path))
        .collect();
    Ok(ShelfPatchExport {
        name: shelf.name,
        root: shelf.root,
        files,
        sections,
    })
}

/// Use Git to decode path quoting and spaces; the section splitter's legacy
/// header heuristic is not authoritative for a verified export.
async fn scoped_shelf_patch_sections(
    exec: &rebased_core::exec::GitExecutor,
    patch: &str,
) -> Result<Vec<(String, String)>, RpcError> {
    let sections = rebased_core::commit::patch::split_patch(patch);
    let names = exec
        .run_with(
            Some(&std::env::temp_dir()),
            &["apply", "--numstat", "-z"],
            rebased_core::exec::ExecOptions {
                input: Some(patch.as_bytes().to_vec()),
                quiet: true,
                ..Default::default()
            },
        )
        .await?;
    let names: Vec<_> = names
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let path = entry
                .splitn(3, |byte| *byte == b'\t')
                .nth(2)
                .and_then(|path| std::str::from_utf8(path).ok())
                .filter(|path| !path.is_empty())
                .ok_or_else(|| invalid("Cannot verify file paths in the shelf patch"))?;
            Ok(path.to_string())
        })
        .collect::<Result<_, RpcError>>()?;
    if names.len() != sections.len() {
        return Err(invalid(
            "Cannot match the shelf patch files to their stored sections",
        ));
    }
    Ok(names
        .into_iter()
        .zip(sections.into_iter().map(|(_, text)| text))
        .collect())
}

fn write_new_shelf_patch(path: &Path, bytes: &[u8]) -> Result<(), RpcError> {
    use std::io::Write;
    if !path.is_absolute() || is_git_metadata_path(&path.to_string_lossy()) {
        return Err(invalid("Choose a shelf patch file outside Git metadata"));
    }
    let parent = path
        .parent()
        .and_then(|dir| dir.canonicalize().ok())
        .ok_or_else(|| invalid("The selected shelf patch folder is not available"))?;
    if is_git_metadata_path(&parent.to_string_lossy()) {
        return Err(invalid("Cannot save a shelf patch into Git metadata"));
    }
    let file = path
        .file_name()
        .ok_or_else(|| invalid("Choose a file destination for the shelf patch"))?;
    let target = parent.join(file);
    // Atomically refuse both existing files and symlinks (including dangling
    // symlinks) so a concurrent rename/creation cannot be truncated.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                invalid("The shelf patch destination already exists. Choose a new filename.")
            } else {
                invalid(format!(
                    "Cannot create shelf patch {}: {error}",
                    target.display()
                ))
            }
        })?;
    file.write_all(bytes).map_err(|error| {
        invalid(format!(
            "Cannot write shelf patch {}: {error}",
            target.display()
        ))
    })
}

async fn shelf_patch(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
    to_clipboard: bool,
) -> Result<Value, RpcError> {
    let notify = |error: RpcError| {
        crate::events::emit_error_toast(app, "Shelf", error.message.clone());
        error
    };
    let export = capture_shelf_patch_export(state, params)
        .await
        .map_err(notify)?;
    let scope = export.paths();
    if to_clipboard {
        write_clipboard(app, &export.text(&scope)).map_err(notify)?;
        return Ok(Value::Null);
    }
    let props = export.props();
    let export = Arc::new(export);
    let dialog_app = app.clone();
    let methods: DialogMethods = Arc::new(move |_dialog_id, method, payload| {
        let app = dialog_app.clone();
        let export = Arc::clone(&export);
        let scope = scope.clone();
        Box::pin(async move {
            match method.as_str() {
                "submit" => {
                    let keys = shelf_export_paths(payload.get("keys"), &scope)?;
                    let patch = export.text(&keys);
                    if bool_field(&payload, "toClipboard") {
                        write_clipboard(&app, &patch)?;
                    } else {
                        let bytes = encode_patch(&patch, payload.get("encoding"))?;
                        // Native Save and exclusive creation happen in one submit.
                        // Cancel keeps the scope dialog open without any output.
                        let chosen = browse_file(&app, &json!("changes.patch")).await?;
                        let Some(path) = chosen.as_str() else {
                            return Ok(DialogStep::KeepOpen);
                        };
                        write_new_shelf_patch(Path::new(path), &bytes)?;
                    }
                    Ok(DialogStep::Resolve(Value::Null))
                }
                _ => Ok(DialogStep::KeepOpen),
            }
        })
    });
    show_dialog(
        app,
        &state.dialogs,
        "commit.createPatch",
        props,
        Some(methods),
    )
    .await?;
    Ok(Value::Null)
}

// ---------------------------------------------------------------- file actions

async fn show_diff(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let keys = match non_empty_list(params, "keys") {
        Some(keys) => keys,
        None => str_field(params, "key").into_iter().collect(),
    };
    if keys.is_empty() {
        return Err(invalid("commit.showDiff requires a file"));
    }
    // One view state for the whole selection (never one build per window).
    let view = state.commit.lock().await.build_state().await.ok();
    for (i, key) in keys.iter().enumerate() {
        let (root, path) =
            split_change_key(key).ok_or_else(|| invalid(format!("invalid change key: {key}")))?;
        let root = require_open_repo(state, &root)?;
        validate_repo_relative_path(&root, &path)?;
        let mut request = DiffWindowRequest::diff(&root, &path, "HEAD", "WORKTREE");
        if let Some(view) = &view {
            if let Some(change) = changes_for_keys(view, &[key.clone()]).first() {
                request.old_path = change.old_path.clone();
            }
        }
        windows::open_diff_window(app, &request)?;
        // Keep the number of simultaneous windows sane for multi-selections.
        if i >= 4 {
            break;
        }
    }
    Ok(Value::Null)
}

fn open_source(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let keys = str_list_field(params, "keys");
    if keys.is_empty() {
        return Err(invalid("commit.openSource requires a file"));
    }
    for key in keys {
        let (root, path) =
            split_change_key(&key).ok_or_else(|| invalid(format!("invalid change key: {key}")))?;
        // Only opened repositories, only paths that stay inside them.
        let root = require_open_repo(state, &root)?;
        let abs = validate_repo_relative_path(&root, &path)?;
        if !abs.exists() {
            return Err(invalid(format!(
                "the file does not exist in the working tree: {path}"
            )));
        }
        open_external_path(&root, &path)?;
    }
    Ok(Value::Null)
}

async fn copy_path(
    state: &AppState,
    params: &Value,
    write: impl FnOnce(&str) -> Result<(), RpcError>,
) -> Result<Value, RpcError> {
    let keys = dialog::require_keys(params, "commit.copyPath")?;
    let kind = str_field(params, "kind").unwrap_or_else(|| "absolute".to_string());
    let view = state.commit.lock().await.build_state().await?;
    let changes = changes_for_keys(&view, &keys);
    if changes.len() != keys.len() {
        return Err(invalid(
            "The selected files changed. Refresh and try again.",
        ));
    }
    let mut lines: Vec<String> = Vec::new();
    for change in &changes {
        let line = match kind.as_str() {
            "name" => change
                .path
                .rsplit('/')
                .next()
                .unwrap_or(&change.path)
                .to_string(),
            "contentRoot" => change.path.clone(),
            "repo" => change.path.clone(),
            "reference" => {
                let branch = view
                    .repos
                    .iter()
                    .find(|r| r.root == change.root)
                    .and_then(|r| r.branch.clone())
                    .unwrap_or_else(|| "HEAD".into());
                format!("{}:{}", branch, change.path)
            }
            "lineNumber" => format!(
                "{}:{}",
                crate::handlers::abs_path(&change.root, &change.path).to_string_lossy(),
                1
            ),
            _ => crate::handlers::abs_path(&change.root, &change.path)
                .to_string_lossy()
                .into_owned(),
        };
        lines.push(line);
    }
    write(&lines.join("\n"))?;
    Ok(Value::Null)
}

async fn conflict_action(
    state: &AppState,
    method: &str,
    params: &Value,
) -> Result<Value, RpcError> {
    let keys = dialog::require_keys(params, method)?;
    let mut commit = state.commit.lock().await;
    match method {
        "revertResolved" => Ok(json!({ "reverted": commit.revert_resolved(Some(&keys)).await? })),
        "acceptYours" | "acceptTheirs" => {
            commit.accept(&keys, method == "acceptYours").await?;
            Ok(Value::Null)
        }
        _ => Err(unknown_method("commit", method)),
    }
}

async fn start_context_merge(
    state: &AppState,
    params: &Value,
) -> Result<(String, String, String), RpcError> {
    let key = str_field(params, "key")
        .ok_or_else(|| invalid("commit.mergeConflict requires a change key"))?;
    let (root, path) =
        split_change_key(&key).ok_or_else(|| invalid(format!("invalid change key: {key}")))?;
    if root.trim().is_empty() {
        return Err(invalid("Merge requires an explicit repository."));
    }
    let (root, repo) = crate::handlers::require_repo(state, Some(root))?;
    crate::handlers::validate_repo_relative_path(&root, &path)?;
    repo.load_status().await?;
    if !repo
        .status()
        .conflicts
        .iter()
        .any(|c| rebased_core::commit::change_key_of(c) == key)
    {
        return Err(invalid(
            "The file is no longer in conflict. Refresh and try again.",
        ));
    }
    let snapshot = state.conflicts.start_session(&repo, None).await?;
    Ok((snapshot.session_id, root, path))
}

async fn merge_conflict(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
) -> Result<Value, RpcError> {
    let (session_id, root, path) = start_context_merge(state, params).await.map_err(|error| {
        crate::events::emit_error_toast(app, "Merge", error.message.clone());
        error
    })?;
    // Opened straight from the context menu: the window finishes its own
    // single-file session (no Conflicts dialog is behind it).
    windows::open_merge_window(app, state, &session_id, &root, &path, None, true).await?;
    Ok(json!({ "sessionId": session_id }))
}

async fn run_banner_operation(
    state: &AppState,
    params: &Value,
) -> Result<Option<engine::OperationOutcome>, RpcError> {
    let root = params["root"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid("Git operation requires an explicit repository"))?;
    let expected = serde_json::from_value(params["expectedOperation"].clone())
        .map_err(|_| invalid("Refresh and select the current operation"))?;
    let action = params["action"]
        .as_str()
        .ok_or_else(|| invalid("Missing banner action"))?;
    let result = state
        .commit
        .lock()
        .await
        .banner_operation(action, root, expected, params["rebaseAbortToken"].as_str())
        .await?;
    if matches!(
        result,
        Some(
            engine::OperationOutcome::Error { .. } | engine::OperationOutcome::LocalChanges { .. }
        )
    ) {
        return Err(invalid("Git could not complete the operation. Check the repository status and Git Console, then retry."));
    }
    Ok(result)
}

pub(super) async fn operation(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
) -> Result<Value, RpcError> {
    let Some(outcome) = run_banner_operation(state, params).await? else {
        return Ok(Value::Null);
    };
    let root = params["root"]
        .as_str()
        .ok_or_else(|| invalid("Missing operation root"))?;
    dialog::open_conflicts_if_any(app, state, root).await?;
    Ok(outcome_json(&outcome))
}

// ---------------------------------------------------------------- helpers

/// Whether every selected shelf is already in "Recently Deleted": deleting
/// it then removes it for good instead of moving it again.
pub fn shelves_in_recycle_bin(shelves: &[ShelfInfo], ids: &[String]) -> bool {
    !ids.is_empty()
        && ids.iter().all(|id| {
            shelves
                .iter()
                .any(|s| &s.id == id && s.deleted == Some(true))
        })
}

fn require_id(params: &Value, context: &str) -> Result<String, RpcError> {
    str_field(params, "id").ok_or_else(|| invalid(format!("{context} requires an id")))
}

fn scoped_unshelve_paths(
    paths: Option<&Value>,
    allowed: &[String],
) -> Result<Vec<String>, RpcError> {
    let paths: Vec<String> = paths
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .ok_or_else(|| invalid("Select at least one shelved file"))?;
    if paths.is_empty() {
        return Err(invalid("Select at least one shelved file"));
    }
    if paths
        .iter()
        .any(|path| path.is_empty() || !allowed.contains(path))
    {
        return Err(invalid("Only the selected shelved files may be unshelved"));
    }
    Ok(paths)
}

fn non_empty_list(params: &Value, key: &str) -> Option<Vec<String>> {
    let list = str_list_field(params, key);
    if list.is_empty() {
        None
    } else {
        Some(list)
    }
}

async fn changelist_names(state: &AppState) -> Vec<String> {
    state
        .commit
        .lock()
        .await
        .changelists()
        .all()
        .iter()
        .filter_map(|l| to_json(l).ok())
        .filter_map(|v| v["name"].as_str().map(str::to_string))
        .collect()
}

/// Unused import guard: `Change` / `CommitViewState` are part of the public
/// helper signatures.
fn _type_anchors(_: &Change, _: &CommitViewState) {}

/// Whether any component of `path` is a git metadata directory (`.git`,
/// case-insensitively — a case-insensitive filesystem would otherwise let
/// `.GIT/hooks/x.patch` land in the metadata directory). The export path is
/// an arbitrary absolute path, so this is a component check, not a
/// repository-relative validation.
fn is_git_metadata_path(path: &str) -> bool {
    Path::new(path)
        .components()
        .any(|component| match component {
            Component::Normal(segment) => segment.eq_ignore_ascii_case(".git"),
            _ => false,
        })
}

// ---------------------------------------------------------------- Stage 2 typed commands
//
// These are the strongly typed `tauri-specta` entry points for the frozen
// `commit.*` method table. They keep the existing [`dispatch`] intact (so
// `rpc.rs` keeps building unchanged during Stage 2) and serialize the typed
// request structs into the very same `Value` the legacy router consumes. That
// preserves every `resolve_repo_relative_path` / `require_root` /
// `require_repo` check and every `RpcError::cancelled` path without
// duplicating the 1600-line dispatch body.

/// Serializes a typed request into the legacy router's `Value` params.
async fn call(
    app: &AppHandle,
    state: &AppState,
    method: &str,
    params: &impl Serialize,
) -> Result<Value, RpcError> {
    let value = serde_json::to_value(params)
        .map_err(|e| RpcError::new("unknown", format!("params serialization failed: {e}")))?;
    dispatch(app, state, method, Some(value)).await
}

/// Lifts a legacy `Value` result into a typed response.
fn parse_result<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, RpcError> {
    serde_json::from_value(value)
        .map_err(|e| RpcError::new("unknown", format!("result serialization failed: {e}")))
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitKeysParams {
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitSetIncludedParams {
    pub keys: Vec<String>,
    pub value: bool,
}

/// `Partial<CommitViewSettings>` — every field is optional (Plan B patch).
#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitSettingsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub group_by_directory: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub group_by_repository: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub show_ignored: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub show_diff_preview: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub show_recycled_shelves: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub double_click: Option<String>,
}

/// `Partial<CommitOptionsState>`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitOptionsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub sign_off: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub extra_move_commit: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub amend: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub amend_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub amend_root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub expected_amend_head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub expected_amend_branch: Option<String>,
    pub keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub push: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub no_verify: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub retry_token: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitAmendMessageParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub hash: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitDraftParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitChangelistTarget {
    pub id: String,
    pub root: String,
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitIdsParams {
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitMoveToChangelistParams {
    pub keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub list_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitUnshelveParams {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitUnshelveSilentlyParams {
    pub ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitDeleteShelfFilesParams {
    pub id: String,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitRenameShelfParams {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitShelfDiffParams {
    pub id: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitShelfPatchParams {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitStashRefParams {
    pub root: String,
    #[serde(rename = "ref")]
    pub ref_name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitStashApplyParams {
    pub root: String,
    #[serde(rename = "ref")]
    pub ref_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub pop: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub reinstate_index: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitRootParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
}

/// Local mirror of `rebased_core::commit::stash::StashFile` (a core type that
/// is not part of the exported `rebased-types` contract).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitStashFile {
    pub root: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub old_path: Option<String>,
    pub status: rebased_types::ChangeStatus,
    pub left: String,
    pub right: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitStashDiffParams {
    pub file: CommitStashFile,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub with_local: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitShowDiffParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub keys: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub key: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitCopyPathParams {
    pub keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitKeyParams {
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitOperationParams {
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub expected_operation: Option<rebased_types::OngoingOperation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub rebase_abort_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitReadyResult {
    pub state: CommitViewState,
    pub draft: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub error: Option<String>,
    pub hook_failed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub retry_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitAmendCandidate {
    pub hash: String,
    pub subject: String,
    pub author: String,
    /// Unix seconds (a JSON number).
    pub date: f64,
    pub root: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitStashApplyResult {
    pub ok: bool,
    pub conflicts: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitMergeConflictResult {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CommitRevertResolvedResult {
    pub reverted: u32,
}

#[tauri::command]
#[specta::specta]
pub async fn commit_ready(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<CommitReadyResult, RpcError> {
    parse_result(call(&app, state.inner(), "ready", &()).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn commit_refresh(app: AppHandle, state: State<'_, AppState>) -> Result<(), RpcError> {
    call(&app, state.inner(), "refresh", &()).await.map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_set_included(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitSetIncludedParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "setIncluded", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_set_included_exactly(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "setIncludedExactly", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_set_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    patch: CommitSettingsPatch,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "setSettings", &patch)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_commit(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitParams,
) -> Result<CommitResult, RpcError> {
    parse_result(call(&app, state.inner(), "commit", &params).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn commit_amend_message(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitAmendMessageParams,
) -> Result<String, RpcError> {
    parse_result(call(&app, state.inner(), "amendMessage", &params).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn commit_amend_candidates(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<CommitAmendCandidate>, RpcError> {
    parse_result(call(&app, state.inner(), "amendCandidates", &()).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn commit_save_draft(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitDraftParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "saveDraft", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_default_author(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<String, RpcError> {
    parse_result(call(&app, state.inner(), "defaultAuthor", &()).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn commit_identity(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitRootParams,
) -> Result<CommitIdentity, RpcError> {
    parse_result(call(&app, state.inner(), "identity", &params).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn commit_set_options(
    app: AppHandle,
    state: State<'_, AppState>,
    patch: CommitOptionsPatch,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "setOptions", &patch)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_rollback(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "rollback", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_add_to_vcs(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "addToVcs", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_remove_from_vcs(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "removeFromVcs", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_ignore(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "ignore", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_delete_files(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "deleteFiles", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_new_changelist(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "newChangelist", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_edit_changelist(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitChangelistTarget,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "editChangelist", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_remove_changelist(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitChangelistTarget,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "removeChangelist", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_set_active_changelist(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitChangelistTarget,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "setActiveChangelist", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_move_to_changelist(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitMoveToChangelistParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "moveToChangelist", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_shelve(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "shelve", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_shelve_silently(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "shelveSilently", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_unshelve(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitUnshelveParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "unshelve", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_unshelve_silently(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitUnshelveSilentlyParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "unshelveSilently", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_delete_shelves(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitIdsParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "deleteShelves", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_delete_shelf_files(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitDeleteShelfFilesParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "deleteShelfFiles", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_restore_shelves(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitIdsParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "restoreShelves", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_clean_shelves(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitRootParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "cleanShelves", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_rename_shelf(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitRenameShelfParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "renameShelf", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_create_patch(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "createPatch", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_copy_patch(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "copyPatch", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_import_patches(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitRootParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "importPatches", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_shelf_diff(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitShelfDiffParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "shelfDiff", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_shelf_compare_with_local(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitShelfDiffParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "shelfCompareWithLocal", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_shelf_create_patch(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitShelfPatchParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "shelfCreatePatch", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_shelf_copy_patch(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitShelfPatchParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "shelfCopyPatch", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_stash_changes(
    app: AppHandle,
    state: State<'_, AppState>,
    params: Option<CommitRootParams>,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "stashChanges", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_stash_files(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitStashRefParams,
) -> Result<Vec<CommitStashFile>, RpcError> {
    parse_result(call(&app, state.inner(), "stashFiles", &params).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn commit_stash_apply(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitStashApplyParams,
) -> Result<CommitStashApplyResult, RpcError> {
    parse_result(call(&app, state.inner(), "stashApply", &params).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn commit_unstash_as(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitStashRefParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "unstashAs", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_stash_drop(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitStashRefParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "stashDrop", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_stash_clear(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitRootParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "stashClear", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_stash_diff(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitStashDiffParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "stashDiff", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_show_diff(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitShowDiffParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "showDiff", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_preview_diff(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitShowDiffParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "previewDiff", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_open_source(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "openSource", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_copy_path(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitCopyPathParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "copyPath", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_resolve_conflicts(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitRootParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "resolveConflicts", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_merge_conflict(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeyParams,
) -> Result<CommitMergeConflictResult, RpcError> {
    parse_result(call(&app, state.inner(), "mergeConflict", &params).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn commit_accept_yours(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "acceptYours", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_accept_theirs(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<(), RpcError> {
    call(&app, state.inner(), "acceptTheirs", &params)
        .await
        .map(|_| ())
}

#[tauri::command]
#[specta::specta]
pub async fn commit_revert_resolved(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitKeysParams,
) -> Result<CommitRevertResolvedResult, RpcError> {
    parse_result(call(&app, state.inner(), "revertResolved", &params).await?)
}

/// `commit.operation` returns the engine's `outcome_json`, whose shape varies
/// by operation; it stays a controlled `serde_json::Value` (Plan B).
#[tauri::command]
#[specta::specta]
pub async fn commit_operation(
    app: AppHandle,
    state: State<'_, AppState>,
    params: CommitOperationParams,
) -> Result<Value, RpcError> {
    call(&app, state.inner(), "operation", &params).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_state;

    #[tokio::test]
    async fn copy_path_variants_use_selected_roots_without_touching_the_system_clipboard() {
        use crate::handlers::test_support::{git, write, Cleanup};
        use rebased_core::commit::change_key;

        let mut cleanup = Cleanup::new();
        let state = test_state();
        let a = cleanup.repo("copy-path-a").canonicalize().unwrap();
        let b = cleanup.repo("copy-path-b").canonicalize().unwrap();
        let relative = "module A/src/[draft] 笔记.txt";
        git(&a, &["checkout", "-qb", "topic/copy"]);
        git(&b, &["checkout", "--detach", "-q", "HEAD"]);
        for dir in [&a, &b] {
            write(dir, relative, "one\ntwo\n");
            crate::handlers::app::open_repo(&state, dir.to_str().unwrap())
                .await
                .unwrap();
        }
        let ka = change_key(a.to_str().unwrap(), relative);
        let kb = change_key(b.to_str().unwrap(), relative);
        assert_eq!(state.active_root().as_deref(), b.to_str());
        let absolute = a.join(relative).to_string_lossy().into_owned();
        // The Commit tree has no editor caret or separate project content root.
        for (kind, expected) in [
            ("absolute", absolute.clone()),
            ("name", "[draft] 笔记.txt".into()),
            ("lineNumber", format!("{absolute}:1")),
            ("contentRoot", relative.into()),
            ("repo", relative.into()),
            ("reference", format!("topic/copy:{relative}")),
        ] {
            let mut captured = Vec::new();
            copy_path(&state, &json!({"kind":kind, "keys":[ka]}), |text| {
                captured.push(text.to_owned());
                Ok(())
            })
            .await
            .unwrap();
            assert_eq!(captured, [expected], "{kind}");
        }
        let mut captured = Vec::new();
        copy_path(
            &state,
            &json!({"kind":"reference", "keys":[kb,ka]}),
            |text| {
                captured.push(text.to_owned());
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_eq!(
            captured,
            [format!("HEAD:{relative}\ntopic/copy:{relative}")]
        );

        let failure = copy_path(&state, &json!({"keys": [ka]}), |text| {
            assert_eq!(text, absolute);
            Err(RpcError::new("clipboard.failed", "mock write failed"))
        })
        .await
        .unwrap_err();
        assert_eq!(failure.code, "clipboard.failed");

        // A closed repository must not silently turn a request into a blank or partial copy.
        crate::handlers::app::close_repo(&state, a.to_str().unwrap()).unwrap();
        captured.clear();
        for keys in [vec![], vec![&ka], vec![&kb, &ka]] {
            let result = copy_path(&state, &json!({"kind":"absolute","keys":keys}), |text| {
                captured.push(text.to_owned());
                Ok(())
            })
            .await;
            assert!(
                captured.is_empty(),
                "unexpected clipboard write for {keys:?}"
            );
            assert!(result.is_err());
        }
    }

    #[tokio::test]
    async fn shelf_export_does_not_widen_explicit_paths() {
        use crate::handlers::test_support as fixture;
        let mut cleanup = fixture::Cleanup::new();
        let dir = cleanup.repo("shelf-export");
        fixture::write(&dir, "dir b/neighbor.txt", "base-neighbor\n");
        fixture::commit_all(&dir, "neighbor");
        fixture::write(&dir, "a.txt", "shelf-selected\n");
        fixture::write(&dir, "dir b/neighbor.txt", "shelf-neighbor\n");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = crate::test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let id = {
            let mut commit = state.commit.lock().await;
            let changes: Vec<_> = commit
                .build_state()
                .await
                .unwrap()
                .changelists
                .into_iter()
                .flat_map(|list| list.changes)
                .collect();
            commit
                .shelve_changes(&changes, "two paths", false)
                .await
                .unwrap()
                .remove(0)
                .id
        };
        let other = cleanup.repo("shelf-export-other");
        fixture::write(&other, "a.txt", "different-repository-shelf\n");
        let other_root = other.canonicalize().unwrap().to_string_lossy().into_owned();
        crate::handlers::app::open_repo(&state, &other_root)
            .await
            .unwrap();
        crate::handlers::app::set_active_repo(&state, &other_root).unwrap();
        let other_id = {
            let mut commit = state.commit.lock().await;
            let changes: Vec<_> = commit
                .build_state()
                .await
                .unwrap()
                .changelists
                .into_iter()
                .flat_map(|list| list.changes)
                .filter(|change| change.root == other_root)
                .collect();
            commit
                .shelve_changes(&changes, "two paths", false)
                .await
                .unwrap()
                .remove(0)
                .id
        };
        let same_name =
            capture_shelf_patch_export(&state, &json!({ "id": other_id, "paths": ["a.txt"] }))
                .await
                .unwrap();
        assert!(same_name
            .text(&same_name.paths())
            .contains("+different-repository-shelf"));
        let index = std::fs::read(dir.join(".git/index")).unwrap();
        let head = fixture::git(&dir, &["rev-parse", "HEAD"]);
        let selected = capture_shelf_patch_export(&state, &json!({ "id": id, "paths": ["a.txt"] }))
            .await
            .unwrap();
        let valid = selected.text(&selected.paths());
        assert_eq!(selected.props()["selected"], json!(["a.txt"]));
        assert_eq!(selected.props()["files"].as_array().unwrap().len(), 1);
        assert_eq!(selected.props()["files"][0]["path"], "a.txt");
        assert!(shelf_export_paths(
            Some(&json!(["a.txt", "dir b/neighbor.txt"])),
            &selected.paths()
        )
        .is_err());
        assert!(shelf_export_paths(Some(&json!([])), &selected.paths()).is_err());
        assert!(shelf_export_paths(None, &selected.paths()).is_err());
        assert_eq!(selected.props()["files"][0]["root"], root);
        assert!(valid.contains("+shelf-selected"));
        assert!(!valid.contains("different-repository-shelf"));
        assert!(!valid.contains("shelf-neighbor"));
        let all = capture_shelf_patch_export(&state, &json!({ "id": id }))
            .await
            .unwrap();
        let whole = all.text(&all.paths());
        assert!(whole.contains("+shelf-selected") && whole.contains("+shelf-neighbor"));
        assert!(all.paths().contains(&"dir b/neighbor.txt".to_string()));
        let spaces = capture_shelf_patch_export(
            &state,
            &json!({ "id": id, "paths": ["dir b/neighbor.txt"] }),
        )
        .await
        .unwrap();
        let spaces = spaces.text(&spaces.paths());
        assert!(spaces.contains("+shelf-neighbor"));
        assert!(!spaces.contains("+shelf-selected"));
        for malformed in [
            json!([]),
            json!([42]),
            json!(["a.txt", "wrong.txt"]),
            json!("a.txt"),
        ] {
            assert!(
                capture_shelf_patch_export(&state, &json!({ "id": id, "paths": malformed }))
                    .await
                    .is_err(),
                "{malformed:?}"
            );
        }
        assert!(
            capture_shelf_patch_export(&state, &json!({ "id": "missing" }))
                .await
                .is_err()
        );
        let compatible = capture_shelf_patch_export(&state, &json!({ "id": id, "paths": null }))
            .await
            .unwrap();
        assert_eq!(compatible.text(&compatible.paths()), whole);

        let output = cleanup.dir("shelf-export-output").join("selected.patch");
        write_new_shelf_patch(&output, valid.as_bytes()).unwrap();
        assert_eq!(std::fs::read(&output).unwrap(), valid.as_bytes());

        // Simulate a different process creating the picked filename immediately
        // before the write, and refuse even a dangling symlink at the leaf.
        let raced = output.with_file_name("appeared.after.pick.patch");
        std::fs::write(&raced, b"created by another process").unwrap();
        assert!(write_new_shelf_patch(&raced, b"should not overwrite").is_err());
        assert_eq!(
            std::fs::read(&raced).unwrap(),
            b"created by another process"
        );
        #[cfg(unix)]
        {
            let link = output.with_file_name("dangling.patch");
            let uncreated = output.with_file_name("must-not-be-created");
            std::os::unix::fs::symlink(&uncreated, &link).unwrap();
            assert!(write_new_shelf_patch(&link, b"must not follow").is_err());
            assert!(!uncreated.exists());
            assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        }
        assert_eq!(fixture::git(&dir, &["rev-parse", "HEAD"]), head);
        assert_eq!(std::fs::read(dir.join(".git/index")).unwrap(), index);
        assert_eq!(
            std::fs::read(dir.join("a.txt")).unwrap(),
            b"shelf-selected\n"
        );
        assert_eq!(
            std::fs::read(other.join("a.txt")).unwrap(),
            b"different-repository-shelf\n"
        );
    }

    mod shelf_rename_dialog {
        use super::*;
        use crate::handlers::test_support::{git, write, Cleanup};
        use rebased_core::commit::shelf::Shelf;
        use std::fs;

        #[tokio::test]
        async fn exact_shelf_rename_keeps_blank_stale_and_cancel_out_of_storage() {
            let mut cleanup = Cleanup::new();
            let mut same_name_repo = |tag| {
                let source = cleanup.repo(tag);
                let root = cleanup.dir(tag).join("project");
                fs::rename(source, &root).unwrap();
                root.canonicalize().unwrap()
            };
            let a = same_name_repo("rename-shelf-a");
            let b = same_name_repo("rename-shelf-b");
            assert_ne!(a, b);
            assert_eq!(a.file_name(), b.file_name());
            let state = Arc::new(test_state());
            for (repo, bytes) in [
                (&a, "A private patch fixture\n"),
                (&b, "B independent patch fixture\n"),
            ] {
                write(repo, "a.txt", bytes);
                crate::handlers::app::open_repo(&state, repo.to_str().unwrap())
                    .await
                    .unwrap();
            }
            let mut shelves = Vec::new();
            for repo in [&a, &b] {
                let status = state.repos.get(repo.to_str().unwrap()).unwrap().status();
                let shelf = state
                    .commit
                    .lock()
                    .await
                    .shelve_changes(&status.changes, "same name", false)
                    .await
                    .unwrap()
                    .remove(0);
                shelves.push(shelf);
            }
            let target = &shelves[0];
            let other = &shelves[1];
            assert_ne!(target.id, other.id);
            let read = || Shelf::new(state.data_dir.clone()).unwrap();
            let list = |shelf: &Shelf, id: &str| {
                shelf.list().into_iter().find(|row| row.id == id).unwrap()
            };
            let stored_before = read();
            let patch_a = fs::read(state.data_dir.join(format!("{}.patch", target.id))).unwrap();
            let patch_b = fs::read(state.data_dir.join(format!("{}.patch", other.id))).unwrap();
            let git_before = [&a, &b].map(|repo| {
                (
                    git(repo, &["rev-parse", "HEAD"]),
                    git(repo, &["ls-files", "-s"]),
                    fs::read(repo.join("a.txt")).unwrap(),
                )
            });
            let open = |shelf: &ShelfInfo| {
                let expected = shelf.clone();
                let state2 = Arc::clone(&state);
                let methods = dialog::submit_operation(move |payload: Value| {
                    let state = Arc::clone(&state2);
                    let expected = expected.clone();
                    async move {
                        submit_shelf_rename(
                            &state,
                            &expected.id,
                            Some(&expected),
                            &payload["message"],
                        )
                        .await
                    }
                });
                state.dialogs.open("log.newCommitMessage", Some(methods))
            };
            let (cancel, cancelled) = open(target);
            assert_eq!(
                dialog::call_core(&state, &cancel, "cancel", Value::Null)
                    .await
                    .unwrap(),
                dialog::DialogCall::Resolved
            );
            assert_eq!(cancelled.await.unwrap(), None);
            assert!(dialog::call_core(
                &state,
                &cancel,
                "submit",
                json!({"message": "unsubmitted draft"})
            )
            .await
            .is_err());
            assert_eq!(read().list(), stored_before.list());

            let (id, result) = open(target);
            crate::handlers::app::set_active_repo(&state, b.to_str().unwrap()).unwrap();
            for blank in [json!("   "), Value::Null] {
                let err = dialog::call_core(&state, &id, "submit", json!({"message":blank}))
                    .await
                    .unwrap_err();
                assert!(err.message.contains("cannot be empty"));
                assert!(state.dialogs.is_pending(&id));
                assert_eq!(read().list(), stored_before.list());
            }
            let metadata = state.data_dir.join("shelf.json");
            let backup = state.data_dir.join("shelf-fixture-original.json");
            let original = fs::read(&metadata).unwrap();
            fs::rename(&metadata, &backup).unwrap();
            fs::create_dir(&metadata).unwrap();
            let failed = dialog::call_core(
                &state,
                &id,
                "submit",
                json!({"message":"  target new name  "}),
            )
            .await;
            let still_pending = state.dialogs.is_pending(&id);
            let cached = state.commit.lock().await.shelf().list();
            let old_bytes = fs::read(&backup).unwrap();
            let blocked_path_preserved = metadata.is_dir();
            fs::remove_dir(&metadata).unwrap();
            fs::rename(&backup, &metadata).unwrap();
            assert!(failed.is_err());
            assert!(still_pending);
            assert!(blocked_path_preserved);
            assert_eq!(old_bytes, original);
            assert_eq!(fs::read(&metadata).unwrap(), original);
            assert_eq!(
                cached,
                stored_before.list(),
                "a failed save must not publish the new name"
            );
            assert_eq!(
                dialog::call_core(
                    &state,
                    &id,
                    "submit",
                    json!({"message":"  target new name  "})
                )
                .await
                .unwrap(),
                dialog::DialogCall::Resolved
            );
            assert_eq!(result.await.unwrap(), Some(Value::Null));
            let after = read();
            assert_eq!(list(&after, &target.id).name, "target new name");
            assert_eq!(list(&after, &other.id), *other);
            let (stale, _stale_receiver) = open(target);
            let err = dialog::call_core(
                &state,
                &stale,
                "submit",
                json!({"message":"stale overwrite"}),
            )
            .await
            .unwrap_err();
            assert!(err.message.contains("changed while"));
            assert!(state.dialogs.is_pending(&stale));
            assert!(
                submit_shelf_rename(&state, "shelf-does-not-exist", None, &json!("unrelated"))
                    .await
                    .is_err()
            );
            assert_eq!(read().list(), after.list());
            assert_eq!(
                fs::read(state.data_dir.join(format!("{}.patch", target.id))).unwrap(),
                patch_a
            );
            assert_eq!(
                fs::read(state.data_dir.join(format!("{}.patch", other.id))).unwrap(),
                patch_b
            );
            assert_eq!(
                [&a, &b].map(|repo| (
                    git(repo, &["rev-parse", "HEAD"]),
                    git(repo, &["ls-files", "-s"]),
                    fs::read(repo.join("a.txt")).unwrap()
                )),
                git_before
            );
        }
    }

    mod shelve_dialog_selection {
        use super::*;
        use crate::handlers::test_support::{commit_all, git, write, Cleanup};
        use rebased_core::commit::change_key;
        use std::fs;

        #[tokio::test]
        async fn shelve_dialog_preflights_reoccupied_rename_source_in_every_root() {
            let mut cleanup = Cleanup::new();
            let a = cleanup.repo("shelve-rename-a").canonicalize().unwrap();
            let b = cleanup.repo("shelve-rename-b").canonicalize().unwrap();
            let ra = a.to_str().unwrap();
            let rb = b.to_str().unwrap();
            write(&a, "a.txt", "A offered edit\n");
            git(&b, &["mv", "a.txt", "renamed.txt"]);
            let state = Arc::new(test_state());
            for root in [ra, rb] {
                crate::handlers::app::open_repo(&state, root).await.unwrap();
            }
            let keys = vec![change_key(ra, "a.txt"), change_key(rb, "renamed.txt")];
            let shown = {
                let view = state.commit.lock().await.build_state().await.unwrap();
                changes_for_keys(&view, &keys)
            };
            assert_eq!(shown.len(), 2);
            assert_eq!(shown[1].old_path.as_deref(), Some("a.txt"));
            write(&b, "a.txt", "B unrelated replacement not offered\n");
            let snapshot = |repo: &Path| {
                (
                    git(repo, &["for-each-ref", "--format=%(refname):%(objectname)"]),
                    git(repo, &["ls-files", "-s"]),
                    git(repo, &["status", "--porcelain=v1", "-z"]),
                    fs::read(repo.join("a.txt")).unwrap(),
                    fs::read(repo.join("renamed.txt")).ok(),
                )
            };
            let before_a = snapshot(&a);
            let before_b = snapshot(&b);
            let state2 = Arc::clone(&state);
            let methods = dialog::submit_operation(move |payload| {
                let shown = shown.clone();
                let state = Arc::clone(&state2);
                async move { shelve_submit(&state, &shown, &payload).await }
            });
            let (id, _closed) = state.dialogs.open("commit.shelve", Some(methods));
            let error = dialog::call_core(
                &state,
                &id,
                "submit",
                json!({"keys":keys,"name":"must not write"}),
            )
            .await
            .unwrap_err();
            assert!(
                error.message.contains("Another file now exists at a.txt"),
                "{error:?}"
            );
            assert!(state.dialogs.is_pending(&id));
            assert!(state.commit.lock().await.shelf().list().is_empty());
            assert_eq!(snapshot(&a), before_a);
            assert_eq!(snapshot(&b), before_b);
        }

        #[tokio::test]
        async fn shelve_dialog_cancel_and_submit_preserve_exact_offered_scope() {
            let mut cleanup = Cleanup::new();
            let a = cleanup.repo("shelve-dialog-a").canonicalize().unwrap();
            let b = cleanup.repo("shelve-dialog-b").canonicalize().unwrap();
            for repo in [&a, &b] {
                for path in ["a*.txt", "alpha.txt", "scope/held.txt"] {
                    write(repo, path, "base\n");
                }
                commit_all(repo, "add scope fixtures");
            }
            write(&a, "a*.txt", "selected A\n");
            write(&a, "alpha.txt", "unselected A glob neighbor\n");
            write(&a, "scope/held.txt", "unselected A subgroup\n");
            write(&b, "a*.txt", "unselected B same path\n");
            write(&b, "scope/held.txt", "offered B subgroup\n");
            let state = Arc::new(test_state());
            let ra = a.to_str().unwrap();
            let rb = b.to_str().unwrap();
            for root in [ra, rb] {
                crate::handlers::app::open_repo(&state, root).await.unwrap();
            }
            crate::handlers::app::set_active_repo(&state, rb).unwrap();
            let target = change_key(ra, "a*.txt");
            let neighbor = change_key(ra, "alpha.txt");
            let subgroup = change_key(rb, "scope/held.txt");
            let foreign = change_key(rb, "a*.txt");
            let keys = vec![target.clone(), neighbor, subgroup.clone()];
            let view = state.commit.lock().await.build_state().await.unwrap();
            let offered = changes_for_keys(&view, &keys);
            assert_eq!(offered.len(), 3);
            let open = || {
                let offered = offered.clone();
                let state2 = Arc::clone(&state);
                let methods = dialog::submit_operation(move |payload| {
                    let offered = offered.clone();
                    let state = Arc::clone(&state2);
                    async move { shelve_submit(&state, &offered, &payload).await }
                });
                state.dialogs.open("commit.shelve", Some(methods))
            };
            let capture = |dir: &Path| {
                (
                    git(dir, &["rev-parse", "HEAD"]),
                    git(dir, &["ls-files", "--stage"]),
                    ["a*.txt", "alpha.txt", "scope/held.txt"]
                        .map(|path| fs::read(dir.join(path)).unwrap()),
                )
            };
            let before_a = capture(&a);
            let before_b = capture(&b);
            let (cancelled, cancelled_result) = open();
            assert_eq!(
                dialog::call_core(&state, &cancelled, "cancel", Value::Null)
                    .await
                    .unwrap(),
                dialog::DialogCall::Resolved
            );
            assert_eq!(cancelled_result.await.unwrap(), None);
            assert!(dialog::call_core(
                &state,
                &cancelled,
                "submit",
                json!({"keys":[&target],"name":"cancelled"})
            )
            .await
            .is_err());
            assert!(state.commit.lock().await.shelf().list().is_empty());
            assert_eq!(capture(&a), before_a);
            assert_eq!(capture(&b), before_b);

            let (id, result) = open();
            for invalid_scope in [
                json!([]),
                json!([&target, 42]),
                json!([&target, &foreign]),
                json!([&target, &target]),
                Value::Null,
            ] {
                let bad = json!({"keys": invalid_scope, "name":"must not exist"});
                assert!(dialog::call_core(&state, &id, "submit", bad).await.is_err());
                assert!(state.dialogs.is_pending(&id));
                assert!(state.commit.lock().await.shelf().list().is_empty());
                assert_eq!(capture(&a), before_a);
                assert_eq!(capture(&b), before_b);
            }
            git(&b, &["restore", "--worktree", "--", "scope/held.txt"]);
            assert!(dialog::call_core(
                &state,
                &id,
                "submit",
                json!({"keys":[&subgroup],"name":"stale-only selection"})
            )
            .await
            .is_err());
            assert!(state.commit.lock().await.shelf().list().is_empty());
            assert_eq!(capture(&a), before_a);
            fs::remove_file(b.join("scope/held.txt")).unwrap();
            write(
                &b,
                "scope/held.txt/new-descendant.txt",
                "unselected replacement directory\n",
            );
            assert!(dialog::call_core(
                &state,
                &id,
                "submit",
                json!({"keys":[&target,&subgroup],"name":"stale mixed selection"})
            )
            .await
            .is_err());
            assert!(state.commit.lock().await.shelf().list().is_empty());
            assert_eq!(capture(&a), before_a);
            assert_eq!(
                fs::read(b.join("scope/held.txt/new-descendant.txt")).unwrap(),
                b"unselected replacement directory\n"
            );
            fs::remove_dir_all(b.join("scope/held.txt")).unwrap();
            write(&b, "scope/held.txt", "offered B subgroup\n");
            assert_eq!(capture(&b), before_b);
            assert_eq!(capture(&a), before_a);

            assert_eq!(
                dialog::call_core(
                    &state,
                    &id,
                    "submit",
                    json!({"keys":[target],"name":"  Typed shelf name  "})
                )
                .await
                .unwrap(),
                dialog::DialogCall::Resolved
            );
            assert_eq!(result.await.unwrap(), Some(Value::Null));
            let commit = state.commit.lock().await;
            let list = commit.shelf().list();
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].name, "Typed shelf name");
            assert_eq!(list[0].root, ra);
            let (_, patch) = commit.shelf_patch_snapshot(&list[0].id).unwrap();
            assert!(patch.contains("+selected A"));
            assert!(!patch.contains("alpha.txt") && !patch.contains("unselected"));
            assert_eq!(
                list[0]
                    .files
                    .iter()
                    .map(|f| f.path.as_str())
                    .collect::<Vec<_>>(),
                ["a*.txt"]
            );
            let after_a = capture(&a);
            assert_eq!(after_a.0, before_a.0);
            assert_eq!(after_a.1, before_a.1);
            assert_eq!(
                after_a.2,
                [
                    b"base\n".to_vec(),
                    before_a.2[1].clone(),
                    before_a.2[2].clone()
                ]
            );
            assert_eq!(capture(&b), before_b);
        }
    }

    mod shelf_compare {
        use super::*;
        use crate::handlers::test_support::{git, write, Cleanup};
        use std::fs;

        async fn request_diff(state: &AppState, params: &Value, local: bool) -> Value {
            let request = shelf_diff_request(state, params, local).await.unwrap();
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
            serde_json::to_value(diff).unwrap()
        }

        fn snapshot(dir: &Path) -> (String, String, Vec<u8>) {
            (
                git(dir, &["rev-parse", "HEAD"]),
                git(dir, &["ls-files", "--stage"]),
                fs::read(dir.join("a.txt")).unwrap(),
            )
        }

        #[tokio::test]
        async fn local_comparison_uses_the_new_path_and_never_substitutes_a_missing_side() {
            let mut cleanup = Cleanup::new();
            let state = test_state();
            let repo = cleanup.repo("shelf-paths").canonicalize().unwrap();
            write(&repo, "gone.txt", "original\n");
            crate::handlers::test_support::commit_all(&repo, "before");
            git(&repo, &["mv", "a.txt", "renamed.txt"]);
            git(&repo, &["rm", "-q", "gone.txt"]);
            write(&repo, "added.txt", "new file\n");
            let root = repo.to_str().unwrap();
            crate::handlers::app::open_repo(&state, root).await.unwrap();
            let status = state.repos.get(root).unwrap().status();
            let mut changes = status.changes;
            changes.extend(status.unversioned);
            let shelf = state
                .commit
                .lock()
                .await
                .shelve_changes(&changes, "paths", false)
                .await
                .unwrap()
                .remove(0);
            let params = |path: &str| json!({"id":shelf.id,"path":path});
            write(&repo, "renamed.txt", "local rename\n");
            write(&repo, "a.txt", "decoy\n");
            let renamed = params("renamed.txt");
            assert_eq!(
                shelf_diff_request(&state, &renamed, false)
                    .await
                    .unwrap()
                    .old_path
                    .as_deref(),
                Some("a.txt")
            );
            assert!(shelf_diff_request(&state, &renamed, true)
                .await
                .unwrap()
                .old_path
                .is_none());
            let diff = request_diff(&state, &renamed, true).await;
            assert_eq!(
                diff["hunks"][0]["lines"],
                json!([{"t":"-","s":"hello"},{"t":"+","s":"local rename"}])
            );
            write(&repo, "added.txt", "local add\n");
            let diff = request_diff(&state, &params("added.txt"), true).await;
            assert_eq!(
                diff["hunks"][0]["lines"],
                json!([{"t":"-","s":"new file"},{"t":"+","s":"local add"}])
            );
            write(&repo, "gone.txt", "restored local\n");
            assert!(shelf_diff_request(&state, &params("gone.txt"), true)
                .await
                .is_err());
            fs::rename(repo.join("renamed.txt"), repo.join("elsewhere.txt")).unwrap();
            assert!(shelf_diff_request(&state, &renamed, true).await.is_err());
            state.repos.close(root);
            assert!(shelf_diff_request(&state, &params("added.txt"), true)
                .await
                .is_err());
        }

        #[tokio::test]
        async fn selected_shelf_compares_stored_content_with_local_not_base_or_another_repo() {
            let mut cleanup = Cleanup::new();
            let state = test_state();
            let a = cleanup.repo("shelf-a").canonicalize().unwrap();
            let b = cleanup.repo("shelf-b").canonicalize().unwrap();
            write(&a, "a.txt", "shelved\n");
            write(&b, "a.txt", "other repo\n");
            let root = a.to_str().unwrap();
            crate::handlers::app::open_repo(&state, root).await.unwrap();
            crate::handlers::app::open_repo(&state, b.to_str().unwrap())
                .await
                .unwrap();
            let changes = state.repos.get(root).unwrap().status().changes;
            let shelf = state
                .commit
                .lock()
                .await
                .shelve_changes(&changes, "selected", true)
                .await
                .unwrap()
                .remove(0);
            assert_eq!(fs::read(a.join("a.txt")).unwrap(), b"hello\n");
            write(&a, "a.txt", "local\n");
            let a_before = snapshot(&a);
            let b_before = snapshot(&b);
            let params = json!({"id":shelf.id,"path":"a.txt"});
            let local = request_diff(&state, &params, true).await;
            assert_eq!(
                local["hunks"][0]["lines"],
                json!([{"t":"-","s":"shelved"},{"t":"+","s":"local"}])
            );
            assert_eq!(local["oldTotal"], 1);
            assert_eq!(local["newTotal"], 1);
            let stored = request_diff(&state, &params, false).await;
            assert_eq!(
                stored["hunks"][0]["lines"],
                json!([{"t":"-","s":"hello"},{"t":"+","s":"shelved"}])
            );
            assert_eq!(stored["oldTotal"], 1);
            assert_eq!(stored["newTotal"], 1);
            assert_eq!(snapshot(&a), a_before);
            assert_eq!(snapshot(&b), b_before);
        }
    }

    mod banner_abort {
        use super::*;
        use crate::handlers::test_support::{commit_all, git, git_may_fail, write, Cleanup};
        use rebased_types::OngoingOperation;
        use std::fs;

        fn fixture(cleanup: &mut Cleanup, linked: bool) -> PathBuf {
            let repo = cleanup.repo("abort-banner");
            git(&repo, &["checkout", "-qb", "feat"]);
            write(&repo, "a.txt", "feature\n");
            commit_all(&repo, "feat");
            git(&repo, &["checkout", "-q", "main"]);
            write(&repo, "a.txt", "main\n");
            commit_all(&repo, "main");
            let root = if linked {
                let path = cleanup.dir("abort-linked").join("checkout");
                git(
                    &repo,
                    &["worktree", "add", "-q", path.to_str().unwrap(), "feat"],
                );
                path
            } else {
                git(&repo, &["checkout", "-q", "feat"]);
                repo
            };
            fs::write(root.join("keep"), b"keep\0bytes").unwrap();
            root.canonicalize().unwrap()
        }

        fn conflict(root: &Path, mode: &str) {
            git_may_fail(root, &["rebase", mode, "main"]);
            assert!(!git(root, &["ls-files", "-u"]).is_empty());
            write(root, "a.txt", "partial resolution\n");
        }

        fn snapshot(root: &Path) -> (String, String, Vec<u8>, Vec<u8>) {
            (
                git(root, &["rev-parse", "HEAD"]),
                git(root, &["ls-files", "--stage"]),
                fs::read(root.join("a.txt")).unwrap(),
                fs::read(root.join("keep")).unwrap(),
            )
        }

        async fn request(state: &AppState, root: &Path) -> Value {
            let root = root.to_str().unwrap();
            crate::handlers::app::open_repo(state, root).await.unwrap();
            let view = ready_state(state).await.unwrap();
            let row = view["state"]["repos"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["root"] == root)
                .unwrap();
            assert_eq!(row["operation"], "rebase");
            assert!(row["rebaseAbortToken"].is_string(), "{row}");
            json!({"action":"abort", "root": root, "expectedOperation": row["operation"], "rebaseAbortToken": row["rebaseAbortToken"]})
        }

        // C09.21: use the actual Branches ready model, not the active repository
        // or the global action list. Verify the exact same wire target as Commit/Log.
        async fn popup_request(state: &AppState, root: &Path, action: &str) -> Value {
            let model = crate::handlers::branches::build_state(state).await.unwrap();
            let root = root.to_str().unwrap();
            assert_eq!(model.repos.len(), 2);
            let row = model.repos.iter().find(|r| r.root == root).unwrap();
            let actions = row.operation_actions.as_ref().unwrap();
            assert!(actions.iter().all(|a| !model.top.contains(a)));
            let ids: Vec<_> = actions
                .iter()
                .map(|a| a.action.as_deref().unwrap())
                .collect();
            assert_eq!(
                ids,
                [
                    "ideagittool.abortOperation",
                    if action == "continue" {
                        "ideagittool.continueOperation"
                    } else {
                        "ideagittool.resolveConflicts"
                    },
                    "ideagittool.skipCommit"
                ]
            );
            json!({"action":action,"root":root,"expectedOperation":row.operation,
                "rebaseAbortToken":row.rebase_abort_token})
        }

        fn log_request(state: &AppState, root: &Path, id: &str) -> Value {
            let repo = state.repos.get(root.to_str().unwrap()).unwrap();
            let head = rebased_core::log::model::repo_head(&repo);
            let wire = json!({"id": id, "args": {"root": root, "expectedOperation": head.operation,
                "rebaseAbortToken": head.rebase_abort_token}});
            crate::handlers::log::banner_log_request(state, id, &wire)
                .unwrap()
                .unwrap()
        }

        #[tokio::test]
        async fn skip_then_continue_targets_only_the_reviewed_step_even_when_head_does_not_move() {
            let mut cleanup = Cleanup::new();
            let state = test_state();
            let a = fixture(&mut cleanup, false);
            let b = fixture(&mut cleanup, false);
            write(&a, "a.txt", "second\n");
            git(&a, &["commit", "-qm", "second", "--", "a.txt"]);
            write(&a, "tail.txt", "later clean step\n");
            git(&a, &["add", "--", "tail.txt"]);
            git(&a, &["commit", "-qm", "tail"]);
            git(&b, &["checkout", "-q", "main"]);
            write(&b, "a.txt", "different upstream\n");
            git(&b, &["commit", "-qm", "other upstream", "--", "a.txt"]);
            git(&b, &["checkout", "-q", "feat"]);
            let main = git(&a, &["rev-parse", "main"]);
            assert_ne!(main, git(&b, &["rev-parse", "main"]));
            conflict(&a, "--merge");
            conflict(&b, "--apply");
            let mut first = request(&state, &a).await;
            first["action"] = json!("skip");
            let other = request(&state, &b).await;
            let untouched = snapshot(&b);
            let before = snapshot(&a);
            let skip = log_request(&state, &a, "ideagittool.skipCommit");
            assert_eq!(skip, first);
            let skip = popup_request(&state, &a, "skip").await;
            assert_eq!(skip, first);
            let mut swapped = skip.clone();
            swapped["root"] = other["root"].clone();
            assert!(run_banner_operation(&state, &swapped).await.is_err());
            assert_eq!(snapshot(&a), before);
            assert_eq!(snapshot(&b), untouched);
            assert_eq!(
                git(&a, &["show", "-s", "--format=%s", "REBASE_HEAD"]).trim(),
                "feat"
            );
            let outcome = run_banner_operation(&state, &skip).await.unwrap().unwrap();
            assert!(matches!(
                outcome,
                engine::OperationOutcome::Conflicts { .. }
            ));
            assert_eq!(git(&a, &["rev-parse", "HEAD"]), main);
            assert_eq!(
                git(&a, &["show", "-s", "--format=%s", "REBASE_HEAD"]).trim(),
                "second"
            );
            assert_eq!(snapshot(&b), untouched);
            let second = snapshot(&a);
            assert_ne!(second.1, before.1);
            assert_eq!(second.3, before.3);
            for action in ["continue", "skip", "abort"] {
                first["action"] = json!(action);
                assert!(run_banner_operation(&state, &first).await.is_err());
                assert_eq!(snapshot(&a), second);
                assert_eq!(snapshot(&b), untouched);
            }
            write(&a, "a.txt", "second resolved\n");
            git(&a, &["add", "--", "a.txt"]);
            let mut current = request(&state, &a).await;
            current["action"] = json!("continue");
            state.set_active_root(Some(b.to_string_lossy().into_owned()));
            assert_ne!(first["rebaseAbortToken"], current["rebaseAbortToken"]);
            assert_eq!(
                current,
                log_request(&state, &a, "ideagittool.continueOperation")
            );
            state
                .repos
                .get(a.to_str().unwrap())
                .unwrap()
                .refresh()
                .await
                .unwrap();
            assert_eq!(popup_request(&state, &a, "continue").await, current);
            write(&a, "a.txt", "later unstaged edit\n");
            let dirty = snapshot(&a);
            assert!(run_banner_operation(&state, &current)
                .await
                .unwrap_err()
                .message
                .contains("unstaged"));
            assert_eq!(snapshot(&a), dirty);
            write(&a, "a.txt", "second resolved\n");
            let outcome = run_banner_operation(&state, &current)
                .await
                .unwrap()
                .unwrap();
            assert!(outcome.is_success(), "{}", outcome.output());
            assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "feat");
            assert_eq!(git(&a, &["rev-parse", "HEAD~2"]), main);
            assert_eq!(
                git(&a, &["log", "--format=%s", "main..HEAD"]).trim(),
                "tail\nsecond"
            );
            assert_eq!(git(&a, &["show", "HEAD:a.txt"]), "second resolved\n");
            assert_eq!(git(&a, &["show", "HEAD:tail.txt"]), "later clean step\n");
            assert_eq!(git(&a, &["status", "--porcelain"]), "?? keep\n");
            assert_eq!(snapshot(&a).3, before.3);
            assert_eq!(snapshot(&b), untouched);
            assert_eq!(
                git(&b, &["show", "-s", "--format=%s", "REBASE_HEAD"]).trim(),
                "feat"
            );
        }

        #[tokio::test]
        async fn resolve_prepares_the_clicked_rows_only_and_dismissal_does_not_stage() {
            let mut cleanup = Cleanup::new();
            let state = test_state();
            let a = fixture(&mut cleanup, false);
            let b = fixture(&mut cleanup, false);
            conflict(&a, "--merge");
            conflict(&b, "--merge");
            request(&state, &a).await;
            request(&state, &b).await;
            let before = (snapshot(&a), snapshot(&b));
            let root = a.to_str().unwrap();
            let (id, payload) = dialog::prepare_conflicts_dialog(&state, root)
                .await
                .unwrap();
            let rows = payload["rows"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["key"], format!("{root}\0a.txt"));
            assert_eq!(rows[0]["root"], root);
            dialog::end_conflict_dialog(&state, &id);
            assert!(dialog::prepare_conflicts_dialog(&state, "").await.is_err());
            assert_eq!((snapshot(&a), snapshot(&b)), before);
        }

        #[tokio::test]
        async fn only_the_confirmed_worktree_aborts_even_if_another_repo_is_active() {
            let mut cleanup = Cleanup::new();
            let state = test_state();
            let a = fixture(&mut cleanup, true);
            let b = fixture(&mut cleanup, false);
            let initial = snapshot(&a);
            conflict(&a, "--merge");
            conflict(&b, "--apply");
            let confirm = request(&state, &a).await;
            let other = request(&state, &b).await;
            let conflicted = snapshot(&a);
            let untouched = snapshot(&b);
            for field in ["root", "expectedOperation", "rebaseAbortToken"] {
                let mut missing = confirm.clone();
                missing.as_object_mut().unwrap().remove(field);
                assert!(run_banner_operation(&state, &missing).await.is_err());
            }
            let mut swapped = confirm.clone();
            swapped["root"] = other["root"].clone();
            assert!(run_banner_operation(&state, &swapped).await.is_err());
            assert_eq!(snapshot(&a), conflicted);
            assert_eq!(snapshot(&b), untouched);

            let abort = log_request(&state, &a, "ideagittool.abortOperation");
            assert_eq!(abort, confirm);
            let abort = popup_request(&state, &a, "abort").await;
            assert_eq!(abort, confirm);
            run_banner_operation(&state, &abort).await.unwrap();
            assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "feat");
            assert_eq!(snapshot(&a), initial);
            assert_eq!(
                state
                    .repos
                    .get(a.to_str().unwrap())
                    .unwrap()
                    .detect_operation(),
                OngoingOperation::None
            );
            assert_eq!(snapshot(&b), untouched);
            assert_eq!(
                state
                    .repos
                    .get(b.to_str().unwrap())
                    .unwrap()
                    .detect_operation(),
                OngoingOperation::Rebase
            );
            assert!(run_banner_operation(&state, &confirm).await.is_err());
            run_banner_operation(&state, &other).await.unwrap();
            assert_eq!(git(&b, &["branch", "--show-current"]).trim(), "feat");
        }

        #[tokio::test]
        async fn old_confirmation_cannot_abort_identical_restart_or_replacement_merge() {
            for mode in ["--merge", "--apply"] {
                let mut cleanup = Cleanup::new();
                let state = test_state();
                let root = fixture(&mut cleanup, false);
                conflict(&root, mode);
                let old = request(&state, &root).await;
                let before = snapshot(&root);
                git(&root, &["rebase", "--abort"]);
                conflict(&root, mode);
                assert_eq!(snapshot(&root), before);
                assert!(run_banner_operation(&state, &old).await.is_err());
                assert_eq!(snapshot(&root), before);
                let new = request(&state, &root).await;
                assert_ne!(old["rebaseAbortToken"], new["rebaseAbortToken"]);
                git(&root, &["rebase", "--abort"]);
                git_may_fail(&root, &["merge", "main"]);
                let merge = snapshot(&root);
                assert!(run_banner_operation(&state, &new).await.is_err());
                assert!(root.join(".git/MERGE_HEAD").is_file());
                assert_eq!(snapshot(&root), merge);
            }
        }

        #[tokio::test]
        async fn git_refusal_is_not_reported_as_success() {
            let mut cleanup = Cleanup::new();
            let state = test_state();
            let root = fixture(&mut cleanup, false);
            conflict(&root, "--merge");
            let confirm = request(&state, &root).await;
            let before = snapshot(&root);
            fs::write(root.join(".git/index.lock"), b"busy").unwrap();
            assert_eq!(
                run_banner_operation(&state, &confirm)
                    .await
                    .unwrap_err()
                    .code,
                "git.failed"
            );
            assert_eq!(snapshot(&root), before);
        }
    }

    #[test]
    fn view_settings_patch_is_partial() {
        let mut settings: CommitViewSettings = serde_json::from_value(json!({
            "groupByDirectory": false,
            "groupByRepository": true,
            "showIgnored": false,
            "doubleClick": "diff",
            "showDiffPreview": false,
            "showRecycledShelves": false,
        }))
        .unwrap();
        apply_view_settings_patch(&mut settings, &json!({ "doubleClick": "source" }));
        assert_eq!(settings.double_click, DoubleClickAction::Source);
        assert!(settings.group_by_repository);
        apply_view_settings_patch(
            &mut settings,
            &json!({ "showIgnored": true, "groupByDirectory": true }),
        );
        assert!(settings.show_ignored);
        assert!(settings.group_by_directory);
    }

    #[tokio::test]
    async fn delete_files_removes_only_the_paths_shown_in_the_confirmation() {
        use crate::handlers::test_support::{git, write, Cleanup};
        use rebased_core::commit::change_key;
        use std::fs;

        let mut cleanup = Cleanup::new();
        let state = test_state();
        let a = cleanup.repo("delete-selected").canonicalize().unwrap();
        let b = cleanup.repo("delete-other").canonicalize().unwrap();
        let target = "dir/[local] file.txt";
        for repo in [&a, &b] {
            write(repo, target, "untracked");
            write(repo, "a.txt", "staged");
            git(repo, &["add", "a.txt"]);
            write(repo, "a.txt", "working");
            crate::handlers::app::open_repo(&state, repo.to_str().unwrap())
                .await
                .unwrap();
        }
        let root = a.to_str().unwrap();
        let keys = [change_key(root, target), change_key(root, "stale.txt")];
        let index = git(&a, &["ls-files", "--stage"]);
        let other_index = git(&b, &["ls-files", "--stage"]);
        for answer in [None, Some(json!({"button":"Cancel"}))] {
            confirmed_delete_files(&state, &keys, |props| async move {
                assert_eq!(props["title"], "Delete Files");
                assert_eq!(
                    props["message"],
                    "Permanently delete 1 file(s)? This cannot be undone."
                );
                assert_eq!(props["details"], format!("{root}: {target}"));
                Ok(answer)
            })
            .await
            .unwrap();
            assert_eq!(fs::read(a.join(target)).unwrap(), b"untracked");
        }

        // A stale selection becomes visible again while the dialog is open.
        confirmed_delete_files(&state, &keys, |props| {
            assert_eq!(props["details"], format!("{root}: {target}"));
            async {
                write(&a, "stale.txt", "new work");
                state.commit.lock().await.refresh().await.unwrap();
                Ok(Some(json!({"button":"Delete"})))
            }
        })
        .await
        .unwrap();
        assert!(!a.join(target).exists());
        assert_eq!(fs::read(a.join("stale.txt")).unwrap(), b"new work");
        assert_eq!(fs::read(b.join(target)).unwrap(), b"untracked");
        assert_eq!(git(&a, &["ls-files", "--stage"]), index);
        assert_eq!(git(&b, &["ls-files", "--stage"]), other_index);
        for repo in [&a, &b] {
            assert_eq!(fs::read(repo.join("a.txt")).unwrap(), b"working");
        }
    }

    #[tokio::test]
    async fn delete_files_refuses_the_whole_selection_if_a_file_was_replaced() {
        use crate::handlers::test_support::{write, Cleanup};
        use rebased_core::commit::change_key;
        use std::fs;

        let mut cleanup = Cleanup::new();
        let state = test_state();
        let repo = cleanup.repo("delete-replaced").canonicalize().unwrap();
        let root = repo.to_str().unwrap();
        write(&repo, "keep.txt", "first");
        write(&repo, "swap.txt", "before");
        fs::remove_file(repo.join("a.txt")).unwrap();
        crate::handlers::app::open_repo(&state, root).await.unwrap();
        let keys = ["keep.txt", "swap.txt", "a.txt", "keep.txt"].map(|path| change_key(root, path));
        let err = confirmed_delete_files(&state, &keys, |props| {
            assert_eq!(
                props["details"],
                format!("{root}: keep.txt\n{root}: swap.txt")
            );
            write(&repo, "new.txt", "after!");
            fs::rename(repo.join("new.txt"), repo.join("swap.txt")).unwrap();
            async { Ok(Some(json!({"button":"Delete"}))) }
        })
        .await
        .unwrap_err();
        assert_eq!(err.code, "invalid");
        assert_eq!(fs::read(repo.join("keep.txt")).unwrap(), b"first");
        assert_eq!(fs::read(repo.join("swap.txt")).unwrap(), b"after!");

        let err = confirmed_delete_files(&state, &keys, |_| {
            fs::remove_file(repo.join("swap.txt")).unwrap();
            write(&repo, "swap.txt/new.txt", "not selected");
            async { Ok(Some(json!({"button":"Delete"}))) }
        })
        .await
        .unwrap_err();
        assert_eq!(err.code, "invalid");
        assert_eq!(fs::read(repo.join("keep.txt")).unwrap(), b"first");
        assert_eq!(
            fs::read(repo.join("swap.txt/new.txt")).unwrap(),
            b"not selected"
        );
    }

    #[tokio::test]
    async fn stash_creation_prefers_the_displayed_repository_to_a_lagging_active_root() {
        let state = test_state();
        assert!(stash_changes_props(&state, &Value::Null).is_err());
        let a = crate::handlers::test_support::init_repo("stash-displayed");
        let b = crate::handlers::test_support::init_repo("stash-active");
        let a_root = a.canonicalize().unwrap().to_string_lossy().into_owned();
        let b_root = b.canonicalize().unwrap().to_string_lossy().into_owned();
        crate::handlers::app::open_repo(&state, &a_root)
            .await
            .unwrap();
        crate::handlers::app::open_repo(&state, &b_root)
            .await
            .unwrap();
        assert_eq!(
            stash_changes_props(&state, &Value::Null).unwrap()["root"],
            b_root
        );
        let props = stash_changes_props(&state, &json!({ "root": a_root })).unwrap();
        assert_eq!(props["root"], a_root);
        assert!(props["repos"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["root"] == b_root));
        assert!(stash_changes_props(&state, &json!({ "root": "/not-open" })).is_err());
        for params in [json!({}), json!({ "root": null })] {
            assert_eq!(
                stash_changes_props(&state, &params).unwrap()["root"],
                b_root
            );
        }
        for params in [
            json!({ "root": "" }),
            json!({ "root": "   " }),
            json!({ "root": 42 }),
            json!({ "root": false }),
            json!({ "root": [] }),
            json!("not a stash request"),
        ] {
            assert_eq!(
                stash_changes_props(&state, &params).unwrap_err().code,
                "invalid"
            );
        }
    }

    #[tokio::test]
    async fn stash_refusal_reports_git_failure_without_changing_local_files_or_stash() {
        use crate::handlers::test_support::{git, init_repo};
        let dir = init_repo("stash-refusal");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let tracked = dir.join("target.txt");
        let unrelated = dir.join("unrelated.txt");
        std::fs::write(&tracked, "base\n").unwrap();
        std::fs::write(&unrelated, "base unrelated\n").unwrap();
        git(&dir, &["add", "--", "target.txt", "unrelated.txt"]);
        git(&dir, &["commit", "-m", "stash refusal fixture"]);
        std::fs::write(&tracked, "from stash\n").unwrap();
        git(&dir, &["stash", "push", "-m", "stash to preserve"]);
        let stash = git(&dir, &["rev-parse", "refs/stash"]);
        std::fs::write(&tracked, "local edit\n").unwrap();
        std::fs::write(&unrelated, "unrelated edit\n").unwrap();

        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        for pop in [false, true] {
            let result = state
                .commit
                .lock()
                .await
                .stash_apply(&root, "stash@{0}", pop, false)
                .await
                .unwrap();
            let error = require_stash_applied(&result).unwrap_err();
            assert!(error.message.contains("overwritten"), "{}", error.message);
            assert_eq!(git(&dir, &["rev-parse", "refs/stash"]), stash);
            assert_eq!(std::fs::read_to_string(&tracked).unwrap(), "local edit\n");
            assert_eq!(
                std::fs::read_to_string(&unrelated).unwrap(),
                "unrelated edit\n"
            );
        }
        let conflict = StashApplyOutcome {
            ok: false,
            conflicts: true,
            error: None,
        };
        assert!(require_stash_applied(&conflict)
            .unwrap_err()
            .message
            .contains("conflicts"));
        let success = StashApplyOutcome {
            ok: true,
            conflicts: false,
            error: None,
        };
        assert!(require_stash_applied(&success).is_ok());
    }

    #[test]
    fn patch_file_export_respects_the_requested_encoding() {
        let mut cleanup = crate::handlers::test_support::Cleanup::new();
        let path = cleanup.dir("patch-encoding").join("changes.patch");
        let utf8 = "+Aé 中文\n".as_bytes();
        write_patch_file(&path, "+Aé 中文\n", None, &[]).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), utf8);

        for (value, patch) in [
            (json!("ascii"), "+é"),
            (json!("latin1"), "+A"),
            (json!("utf16le"), "+A"),
            (json!("unknown"), "+A"),
            (json!(5), "+A"),
        ] {
            assert!(write_patch_file(&path, patch, Some(&value), &[]).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), utf8);
        }

        assert!(write_patch_file(&path, "+A\n", Some(&json!("ascii")), &[]).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), utf8);
        let ascii = path.with_file_name("new-ascii.patch");
        write_patch_file(&ascii, "+A\n", Some(&json!("ascii")), &[]).unwrap();
        assert_eq!(std::fs::read(&ascii).unwrap(), b"+A\n");
    }

    #[tokio::test]
    async fn shelf_picker_cancel_reopen_and_confirm_only_import_to_the_reviewed_clone() {
        use crate::handlers::test_support::{git, write, Cleanup};
        use rebased_core::commit::shelf::Shelf;
        use std::fs;
        use tauri_plugin_dialog::FilePath;

        let mut cleanup = Cleanup::new();
        let state = test_state();
        let mut clone = |tag| {
            let root = cleanup.dir(tag).join("project");
            fs::rename(cleanup.repo(tag), &root).unwrap();
            write(&root, "a.txt", tag);
            git(&root, &["add", "a.txt"]);
            write(&root, "a.txt", "unstaged\n");
            root.canonicalize().unwrap()
        };
        let a = clone("shelf-picker-a");
        let b = clone("shelf-picker-b");
        for root in [&b, &a] {
            crate::handlers::app::open_repo(&state, root.to_str().unwrap())
                .await
                .unwrap();
        }
        let selected = b.to_str().unwrap();
        assert_eq!(state.active_root().as_deref(), a.to_str());
        let dir = cleanup.dir("selected");
        let literal = dir.join("补丁 [1].patch");
        let diff = git(&b, &["diff", "--binary", "--", "a.txt"]);
        fs::write(&literal, format!("\u{feff}{diff}")).unwrap();
        fs::write(dir.join("补丁 1.patch"), "not this one").unwrap();
        write(&b, "a.txt", "different local content\n");
        let snapshot = || {
            [&a, &b].map(|repo| {
                (
                    git(repo, &["rev-parse", "HEAD"]),
                    git(repo, &["ls-files", "--stage"]),
                    fs::read(repo.join(".git/index")).unwrap(),
                    fs::read(repo.join("a.txt")).unwrap(),
                )
            })
        };
        let before = snapshot();
        let stored = || Shelf::new(state.data_dir.clone()).unwrap();
        let params = json!({ "root": selected });
        for bad in [json!({}), json!({"root":""}), json!({"root":dir})] {
            assert!(
                import_patches(&state, &bad, |_| async { panic!("no implicit picker") })
                    .await
                    .is_err()
            );
        }
        assert!(!import_patches(&state, &params, |root| async move {
            assert_eq!(root, selected);
            Ok(None)
        })
        .await
        .unwrap());
        assert_eq!(snapshot(), before);
        let picked = || Some(vec![FilePath::Path(literal.clone())]);
        assert!(import_patches(&state, &params, |_| async {
            assert!(state.repos.close(selected));
            state.repos.open(&b).await.unwrap().unwrap();
            Ok(picked())
        })
        .await
        .unwrap_err()
        .message
        .contains("changed"));
        assert!(stored().list().is_empty());
        assert_eq!(snapshot(), before);
        assert!(import_patches(&state, &params, |root| async move {
            assert_eq!(root, selected);
            Ok(picked())
        })
        .await
        .unwrap());
        let saved = stored();
        let rows = saved.list();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "补丁 [1]");
        assert_eq!(rows[0].root, selected);
        assert_eq!(rows[0].files[0].path, "a.txt");
        assert_eq!(saved.read_patch(&rows[0].id), diff);
        assert_eq!(snapshot(), before);
    }

    #[tokio::test]
    async fn utf8_patch_export_roundtrips_through_shelf_file_import() {
        use crate::handlers::test_support::{git, write, Cleanup};
        use rebased_core::commit::shelf::{import_patch_files, Shelf};
        let mut cleanup = Cleanup::new();
        let repo = cleanup.repo("encoded-patch-source");
        let storage = cleanup.dir("encoded-patch-shelf");
        let path = storage.join("changes.patch");
        write(&repo, "a.txt", "café 中文 😀\n");
        let diff = git(&repo, &["diff", "--binary", "--", "a.txt"]);
        let original_index = git(&repo, &["ls-files", "--stage"]);
        write_patch_file(&path, &diff, Some(&json!("utf8")), &[]).unwrap();

        let mut shelf = Shelf::new(storage.join("shelf")).unwrap();
        import_patch_files(&mut shelf, &repo.to_string_lossy(), &[path])
            .await
            .unwrap();
        let saved = shelf.list();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].files[0].path, "a.txt");
        assert_eq!(shelf.read_patch(&saved[0].id), diff);
        assert!(shelf.read_patch(&saved[0].id).contains("+café 中文 😀"));
        assert_eq!(git(&repo, &["ls-files", "--stage"]), original_index);
    }

    #[test]
    fn patch_export_paths_reject_git_metadata() {
        assert!(is_git_metadata_path("/repo/.git/hooks/x.patch"));
        assert!(is_git_metadata_path("/repo/.GIT/x.patch"));
        assert!(is_git_metadata_path("repo/.Git/objects/x.patch"));
        assert!(is_git_metadata_path(".git"));
        // Ordinary names that merely share the prefix are allowed.
        assert!(!is_git_metadata_path("/repo/.gitignore"));
        assert!(!is_git_metadata_path("/repo/src/.gitkeep.diff"));
        assert!(!is_git_metadata_path("/repo/src/change.patch"));
    }

    #[test]
    fn mutating_methods_broadcast_state() {
        assert!(is_mutating("commit"));
        assert!(is_mutating("shelve"));
        assert!(!is_mutating("ready"));
        assert!(!is_mutating("stashFiles"));
        assert!(!is_mutating("showDiff"));
        // `identity` only reads the git config: no state broadcast.
        assert!(!is_mutating("identity"));
    }

    #[tokio::test]
    async fn commit_option_patches_override_author_and_sign_off_only_the_requested_commit() {
        use crate::handlers::test_support::{git, write, Cleanup};
        use rebased_core::commit::change_key;
        let mut cleanup = Cleanup::new();
        let a = cleanup.repo("options-a").canonicalize().unwrap();
        let b = cleanup.repo("options-b").canonicalize().unwrap();
        let state = test_state();
        for (dir, name, email) in [
            (&a, "Alice", "alice@example.com"),
            (&b, "Bob", "bob@example.com"),
        ] {
            git(dir, &["config", "user.name", name]);
            git(dir, &["config", "user.email", email]);
            write(dir, "a.txt", "local\n");
            crate::handlers::app::open_repo(&state, dir.to_str().unwrap())
                .await
                .unwrap();
        }
        let root = b.to_str().unwrap();
        let snapshot = |dir: &Path| {
            (
                git(dir, &["rev-parse", "HEAD"]),
                git(dir, &["ls-files", "--stage"]),
                std::fs::read(dir.join("a.txt")).unwrap(),
            )
        };
        let before = (snapshot(&a), snapshot(&b));
        let key = change_key(root, "a.txt");
        let identity = state
            .commit
            .lock()
            .await
            .identity_for_root(Some(root))
            .await
            .unwrap();
        assert_eq!(identity.name, "Bob");
        assert_eq!(identity.email, "bob@example.com");
        // Options persist as one shared preference. Setting them does not edit either repo.
        set_options(&state, &json!({"author": "Reviewer <review@example.com>"}))
            .await
            .unwrap();
        set_options(&state, &json!({"signOff": true}))
            .await
            .unwrap();
        let options = state
            .commit
            .lock()
            .await
            .build_state()
            .await
            .unwrap()
            .options;
        assert_eq!(options.author, "Reviewer <review@example.com>");
        assert!(options.sign_off);
        assert_eq!((snapshot(&a), snapshot(&b)), before);
        let result = state
            .commit
            .lock()
            .await
            .commit("override", false, None, std::slice::from_ref(&key))
            .await
            .unwrap();
        assert!(result.ok, "{result:?}");
        assert_eq!(result.committed_roots, [root]);
        assert_eq!(git(&b, &["log", "-1", "--format=%an <%ae>|%cn <%ce>|%B"]).trim_end(),
            "Reviewer <review@example.com>|Bob <bob@example.com>|override\n\nSigned-off-by: Bob <bob@example.com>");
        assert_eq!(git(&b, &["rev-parse", "HEAD^"]), before.1 .0);
        write(&b, "a.txt", "next\n");
        set_options(&state, &json!({"author": "", "signOff": false}))
            .await
            .unwrap();
        let result = state
            .commit
            .lock()
            .await
            .commit("default", false, None, &[key])
            .await
            .unwrap();
        assert!(result.ok, "{result:?}");
        assert_eq!(
            git(&b, &["log", "-1", "--format=%an <%ae>|%B"]).trim_end(),
            "Bob <bob@example.com>|default"
        );
        assert_eq!(git(&b, &["show", ":a.txt"]), "next\n");
        assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"next\n");
        assert_eq!(snapshot(&a), before.0);
    }

    /// `commit.identity` answers the camelCase wire shape used by the web view.
    #[tokio::test]
    async fn identity_method_returns_the_camel_case_payload() {
        let dir = crate::handlers::test_support::init_repo("commit-identity");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        for (key, value) in [
            ("commit.gpgsign", "true"),
            ("gpg.format", "ssh"),
            ("user.signingkey", "KEY123"),
        ] {
            crate::handlers::test_support::git(&dir, &["config", key, value]);
        }
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();

        let identity = state.commit.lock().await.identity().await.unwrap();
        let value = to_json(&identity).unwrap();
        assert_eq!(value["name"], "Test");
        assert_eq!(value["email"], "test@example.com");
        assert_eq!(value["signingEnabled"], true);
        assert_eq!(value["signingKey"], "KEY123");
        assert_eq!(value["gpgFormat"], "ssh");
    }

    #[test]
    fn required_ids_are_validated() {
        assert!(require_id(&json!({}), "x").is_err());
        assert_eq!(
            require_id(&json!({ "id": "shelf-1" }), "x").unwrap(),
            "shelf-1"
        );
    }

    #[test]
    fn unshelve_scope_is_preserved_and_cannot_expand() {
        let params: CommitUnshelveParams =
            serde_json::from_value(json!({ "id": "shelf-1", "paths": ["a.txt"] })).unwrap();
        let payload = serde_json::to_value(params).unwrap();
        let available = vec!["a.txt".to_string(), "b.txt".to_string()];
        let selected = scoped_unshelve_paths(payload.get("paths"), &available).unwrap();
        assert_eq!(selected, ["a.txt"]);
        assert_eq!(
            scoped_unshelve_paths(Some(&json!(["a.txt"])), &selected).unwrap(),
            ["a.txt"]
        );
        for invalid_selection in [
            json!([]),
            json!(["b.txt"]),
            json!(["a.txt", "b.txt"]),
            json!([""]),
            json!(null),
            json!("a.txt"),
            json!([1]),
        ] {
            assert!(scoped_unshelve_paths(Some(&invalid_selection), &selected).is_err());
        }
        assert!(scoped_unshelve_paths(None, &selected).is_err());
        let whole: CommitUnshelveParams =
            serde_json::from_value(json!({ "id": "shelf-1" })).unwrap();
        assert!(serde_json::to_value(whole).unwrap().get("paths").is_none());
    }

    #[test]
    fn empty_lists_become_none() {
        assert_eq!(non_empty_list(&json!({ "paths": [] }), "paths"), None);
        assert_eq!(
            non_empty_list(&json!({ "paths": ["a"] }), "paths"),
            Some(vec!["a".to_string()])
        );
    }

    #[tokio::test]
    async fn move_changelist_requires_a_live_destination_and_preserves_both_repositories() {
        use crate::handlers::test_support::{git, write, Cleanup};
        let mut cleanup = Cleanup::new();
        let state = test_state();
        let a = cleanup.repo("move-list-a").canonicalize().unwrap();
        let b = cleanup.repo("move-list-b").canonicalize().unwrap();
        for dir in [&a, &b] {
            write(dir, "a.txt", "index\n");
            git(dir, &["add", "a.txt"]);
            write(dir, "a.txt", &format!("local {dir:?}\n"));
            write(dir, "untracked.txt", "not eligible\n");
            crate::handlers::app::open_repo(&state, dir.to_str().unwrap())
                .await
                .unwrap();
        }
        let snapshot = |dir: &Path| {
            (
                git(dir, &["rev-parse", "HEAD"]),
                git(dir, &["ls-files", "--stage"]),
                std::fs::read(dir.join(".git/index")).unwrap(),
                std::fs::read(dir.join("a.txt")).unwrap(),
                std::fs::read(dir.join("untracked.txt")).unwrap(),
            )
        };
        let before = (snapshot(&a), snapshot(&b));
        let key =
            |dir: &Path, path: &str| rebased_core::commit::change_key(dir.to_str().unwrap(), path);
        let selected = key(&a, "a.txt");
        let other = key(&b, "a.txt");
        let (active, dest) = {
            let mut commit = state.commit.lock().await;
            commit.build_state().await.unwrap();
            let active = commit.changelists().list_of(&selected);
            let dest = commit.new_changelist("Review", None, false, None).unwrap();
            (active, dest)
        };
        for params in [
            json!({"keys": [selected]}),
            json!({"keys": [selected], "listId": "missing"}),
            json!({"keys": [selected, key(&a, "untracked.txt")], "listId": dest}),
            json!({"keys": [selected, key(&a, "gone.txt")], "listId": dest}),
        ] {
            assert!(
                move_to_changelist(&state, &params).await.is_err(),
                "{params}"
            );
            assert_eq!(
                state.commit.lock().await.changelists().list_of(&selected),
                active
            );
        }
        move_to_changelist(&state, &json!({"keys":[selected], "listId":dest}))
            .await
            .unwrap();
        let commit = state.commit.lock().await;
        assert_eq!(commit.changelists().list_of(&selected), dest);
        assert_eq!(commit.changelists().list_of(&other), active);
        assert_eq!(
            to_json(commit.changelists().active()).unwrap()["id"],
            active
        );
        assert_eq!((snapshot(&a), snapshot(&b)), before);
    }

    #[tokio::test]
    async fn changelists_are_reachable_through_the_state() {
        let state = test_state();
        let names = changelist_names(&state).await;
        assert!(!names.is_empty(), "the default changelist always exists");
    }

    #[test]
    fn stash_push_options_carry_the_dialog_fields() {
        let opts = StashPushOptions {
            message: Some("wip".into()),
            keep_index: true,
            include_untracked: true,
        };
        assert_eq!(opts.message.as_deref(), Some("wip"));
        assert!(opts.keep_index && opts.include_untracked);
    }

    fn view_with_change() -> (CommitViewState, String) {
        let change = Change {
            root: "/repo".into(),
            path: "src/a.rs".into(),
            old_path: None,
            status: rebased_types::ChangeStatus::Modified,
            index: None,
            work_tree: None,
            additions: None,
            deletions: None,
            binary: None,
        };
        let key = rebased_core::commit::change_key_of(&change);
        let view: CommitViewState = serde_json::from_value(json!({
            "repos": [],
            "changelists": [{
                "id": "cl-default",
                "name": "Default",
                "isDefault": true,
                "files": [key],
                "changes": [change],
            }],
            "unversioned": [],
            "ignored": [],
            "conflicts": [],
            "included": [],
            "settings": {
                "groupByDirectory": true,
                "groupByRepository": true,
                "showIgnored": false,
                "doubleClick": "diff",
                "showDiffPreview": false,
                "showRecycledShelves": false,
            },
            "options": { "author": "", "signOff": false, "extraMoveCommit": false },
            "shelves": [],
            "stashes": [],
            "messageHistory": [],
            "loading": false,
        }))
        .unwrap();
        (view, key)
    }

    /// `commit.createPatch` props: keyed files, the Commit settings grouping
    /// and the `utf8` `<select>` encoding value.
    #[test]
    fn create_patch_props_are_keyed_and_grouped() {
        let (view, key) = view_with_change();
        let props = create_patch_props(&view, std::slice::from_ref(&key));
        assert_eq!(props["encoding"], "utf8");
        assert_eq!(props["groupByDirectory"], true);
        assert_eq!(props["selected"][0], key.as_str());
        assert_eq!(props["files"][0]["key"], key.as_str());
        assert_eq!(props["files"][0]["path"], "src/a.rs");
        assert_eq!(props["files"][0]["root"], "/repo");
    }

    #[test]
    fn browse_file_suggestions_keep_only_the_file_name() {
        assert_eq!(
            browse_suggested_name(&json!("/tmp/out/changes.patch")).as_deref(),
            Some("changes.patch")
        );
        assert_eq!(
            browse_suggested_name(&json!({ "path": "/tmp/a b.patch" })).as_deref(),
            Some("a b.patch")
        );
        assert_eq!(browse_suggested_name(&Value::Null), None);
        assert_eq!(browse_suggested_name(&json!("/tmp/")), None);
    }

    /// `commit.editChangelist` must not list the edited list itself, or the
    /// dialog opens with a duplicate-name error and a disabled OK button.
    #[tokio::test]
    async fn edit_changelist_excludes_its_own_name() {
        let state = crate::test_state();
        let mut commit = state.commit.lock().await;
        commit.edit_changelist("default", "Default", None).unwrap();
        let id = commit.new_changelist("Feature", None, false, None).unwrap();
        let props = edit_changelist_props(commit.changelists(), &id).unwrap();
        assert_eq!(props["mode"], "edit");
        assert_eq!(props["name"], "Feature");
        // The other list is offered for validation, the edited one is not.
        assert_eq!(props["existing"], json!(["Default"]));
        assert!(!props["existing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "Feature"));
        assert!(edit_changelist_props(commit.changelists(), "cl-missing").is_err());
    }

    #[test]
    fn recycle_bin_shelves_are_deleted_permanently() {
        let shelf = |id: &str, deleted: Option<bool>| -> ShelfInfo {
            serde_json::from_value(json!({
                "id": id,
                "root": "/repo",
                "name": id,
                "date": 0,
                "files": [],
                "deleted": deleted,
            }))
            .unwrap()
        };
        let shelves = vec![shelf("a", Some(true)), shelf("b", None)];
        assert!(shelves_in_recycle_bin(&shelves, &["a".to_string()]));
        assert!(!shelves_in_recycle_bin(&shelves, &["b".to_string()]));
        // A mixed or unknown selection is a normal (recoverable) delete.
        assert!(!shelves_in_recycle_bin(
            &shelves,
            &["a".to_string(), "b".to_string()]
        ));
        assert!(!shelves_in_recycle_bin(&shelves, &["nope".to_string()]));
        assert!(!shelves_in_recycle_bin(&shelves, &[]));
    }

    fn stash_file(left: &str, right: &str) -> StashFile {
        serde_json::from_value(json!({
            "root": "/repo",
            "path": "a.txt",
            "oldPath": null,
            "status": "M",
            "left": left,
            "right": right,
        }))
        .unwrap()
    }

    /// `commit.stashDiff` with `withLocal`: `before` / `after` pick the
    /// stash side compared with the working tree instead of both sides.
    #[test]
    fn stash_diff_with_local_picks_the_stash_side() {
        let file = stash_file("LEFT", "RIGHT");
        assert_eq!(
            stash_diff_revisions(&file, Some("before")).unwrap(),
            ("LEFT".to_string(), "WORKTREE".to_string())
        );
        assert_eq!(
            stash_diff_revisions(&file, Some("after")).unwrap(),
            ("RIGHT".to_string(), "WORKTREE".to_string())
        );
        assert_eq!(
            stash_diff_revisions(&file, None).unwrap(),
            ("LEFT".to_string(), "RIGHT".to_string())
        );
        let empty = stash_file("", "");
        assert!(stash_diff_revisions(&empty, None).is_err());
        assert!(stash_diff_revisions(&empty, Some("before")).is_err());
    }

    #[tokio::test]
    async fn stash_diff_pins_repository_and_historical_sides_without_taking_index_content() {
        use crate::handlers::test_support as fixture;
        let mut cleanup = fixture::Cleanup::new();
        let a = cleanup.repo("stash-read-only-a");
        let b = cleanup.repo("stash-read-only-b");
        let mut old = Vec::new();
        let mut roots = Vec::new();
        for (label, dir) in [("A", &a), ("B", &b)] {
            fixture::write(dir, "a.txt", &format!("{label}-BASE-FIRST\n"));
            fixture::write(dir, "z-shared.txt", &format!("{label}-BASE-SELECTED\n"));
            fixture::commit_all(dir, "stash base");
            fixture::write(dir, "a.txt", &format!("{label}-OLDER-FIRST\n"));
            fixture::write(dir, "z-shared.txt", &format!("{label}-OLDER-SELECTED\n"));
            fixture::git(dir, &["stash", "push", "-q", "-m", "same label"]);
            old.push(
                fixture::git(dir, &["rev-parse", "stash@{0}"])
                    .trim()
                    .to_owned(),
            );
            fixture::write(dir, "z-shared.txt", &format!("{label}-NEWER-STASH\n"));
            fixture::git(dir, &["stash", "push", "-q", "-m", "same label"]);
            fixture::write(dir, "a.txt", &format!("{label}-INDEX-FIRST\n"));
            fixture::git(dir, &["add", "--", "a.txt"]);
            fixture::write(dir, "a.txt", &format!("{label}-WORKTREE-FIRST\n"));
            fixture::write(dir, "z-shared.txt", &format!("{label}-CURRENT-INDEX\n"));
            fixture::git(dir, &["add", "--", "z-shared.txt"]);
            fixture::write(dir, "z-shared.txt", &format!("{label}-CURRENT-WORKTREE\n"));
            roots.push(dir.canonicalize().unwrap().to_string_lossy().into_owned());
        }
        let state = test_state();
        for root in &roots {
            crate::handlers::app::open_repo(&state, root).await.unwrap();
        }
        crate::handlers::app::set_active_repo(&state, &roots[1]).unwrap();
        let snapshot = |dir: &Path| {
            (
                fixture::git(dir, &["show-ref"]),
                std::fs::read(dir.join(".git/index")).unwrap(),
                std::fs::read(dir.join("z-shared.txt")).unwrap(),
                std::fs::read(dir.join("a.txt")).unwrap(),
            )
        };
        let before = [snapshot(&a), snapshot(&b)];
        for (i, label) in ["A", "B"].into_iter().enumerate() {
            let files = state
                .commit
                .lock()
                .await
                .stash_files(&roots[i], &old[i])
                .await
                .unwrap();
            let alias = state
                .commit
                .lock()
                .await
                .stash_files(&roots[i], "stash@{1}")
                .await
                .unwrap();
            assert_eq!(json!(alias), json!(files)); // reflog alias output is frozen to the exact SHA
            assert_eq!(files[0].path, "a.txt");
            assert!(files.iter().all(|file| file.root == roots[i]
                && file.left == format!("{}^1", old[i])
                && file.right == old[i]));
            // B191 uses the first path of the captured stash, not the stash
            // currently occupying its ordinal, selected file, or staged blob.
            let first = &files[0];
            let params = json!({"file":first, "withLocal":"after"});
            let request = stash_diff_request(&state, &params).await.unwrap();
            assert_eq!(request.repo_root, roots[i]);
            assert_eq!(request.path, "a.txt");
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
            assert_eq!(
                diff.hunks
                    .iter()
                    .flat_map(|h| &h.lines)
                    .map(|line| line.s.clone())
                    .collect::<Vec<_>>(),
                [
                    format!("{label}-OLDER-FIRST"),
                    format!("{label}-WORKTREE-FIRST")
                ]
            );
            let selected = files
                .iter()
                .find(|file| file.path == "z-shared.txt")
                .unwrap();
            let source =
                crate::handlers::repo::read_file_at(&state, &selected.root, &selected.path, None)
                    .await
                    .unwrap();
            assert_eq!(source.content, Some(format!("{label}-CURRENT-WORKTREE\n")));
            for (side, left, right) in [
                (None, "BASE-SELECTED", "OLDER-SELECTED"),
                (Some("after"), "OLDER-SELECTED", "CURRENT-WORKTREE"),
                (Some("before"), "BASE-SELECTED", "CURRENT-WORKTREE"),
            ] {
                let mut params = json!({ "file": selected });
                if let Some(side) = side {
                    params["withLocal"] = json!(side);
                }
                let request = stash_diff_request(&state, &params).await.unwrap();
                assert_eq!(request.repo_root, roots[i]);
                assert_eq!(request.path, "z-shared.txt");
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
                    .map(|line| line.s.clone())
                    .collect();
                assert_eq!(
                    lines,
                    [format!("{label}-{left}"), format!("{label}-{right}")]
                );
            }
        }
        assert_eq!([snapshot(&a), snapshot(&b)], before);

        let original = state
            .commit
            .lock()
            .await
            .stash_files(&roots[1], &old[1])
            .await
            .unwrap()
            .remove(0);
        for (root, path) in [
            (&roots[0], "a.txt"),
            (&roots[1], "unrelated.txt"),
            (&roots[1], "../outside"),
        ] {
            let mut wrong = original.clone();
            wrong.root = root.clone();
            wrong.path = path.to_owned();
            assert!(
                stash_diff_request(&state, &json!({"file":wrong, "withLocal":"after"}))
                    .await
                    .is_err()
            );
        }
        assert_eq!([snapshot(&a), snapshot(&b)], before);
        // Simulate an independent removal: Git still resolves the object but
        // no current stash row in B authorizes the open menu.
        fixture::git(&b, &["stash", "drop", "-q", "stash@{1}"]);
        assert_eq!(
            fixture::git(&b, &["rev-parse", "--verify", &old[1]]).trim(),
            old[1]
        );
        let removed = [snapshot(&a), snapshot(&b)];
        let params = json!({"file":original, "withLocal":"after"});
        assert!(
            stash_diff_request(&state, &params).await.is_err(),
            "a dropped stash must not be opened"
        );
        assert!(unstash_view_files(&state, &roots[1], &old[1])
            .await
            .is_err());
        assert_eq!([snapshot(&a), snapshot(&b)], removed);
    }

    #[tokio::test]
    async fn stash_untracked_diff_never_uses_current_head_for_the_empty_side() {
        use crate::handlers::test_support as fixture;
        let mut cleanup = fixture::Cleanup::new();
        let dir = cleanup.repo("stash-untracked-empty-side");
        let path = "same-name.txt";
        fixture::write(&dir, path, "STASH-UNTRACKED\n");
        fixture::git(&dir, &["stash", "push", "-q", "-u", "-m", "untracked"]);
        let hash = fixture::git(&dir, &["rev-parse", "stash@{0}"]);
        fixture::write(&dir, path, "CURRENT-HEAD-UNRELATED\n");
        fixture::commit_all(&dir, "started tracking the same name");
        fixture::write(&dir, path, "CURRENT-INDEX-UNRELATED\n");
        fixture::git(&dir, &["add", "--", path]);
        fixture::write(&dir, path, "CURRENT-WORKTREE\n");
        let refs = fixture::git(&dir, &["show-ref"]);
        let index = std::fs::read(dir.join(".git/index")).unwrap();
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let files = state
            .commit
            .lock()
            .await
            .stash_files(&root, hash.trim())
            .await
            .unwrap();
        let file = files.iter().find(|entry| entry.path == path).unwrap();
        assert_eq!(file.right, format!("{}^3", hash.trim()));
        for (side, expected) in [
            (None, vec!["STASH-UNTRACKED"]),
            (Some("before"), vec!["CURRENT-WORKTREE"]),
            (Some("after"), vec!["STASH-UNTRACKED", "CURRENT-WORKTREE"]),
        ] {
            let mut params = json!({ "file": file });
            if let Some(side) = side {
                params["withLocal"] = json!(side);
            }
            let request = stash_diff_request(&state, &params).await.unwrap();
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
            assert_eq!(lines, expected, "{side:?}");
        }
        assert_eq!(fixture::git(&dir, &["show-ref"]), refs);
        assert_eq!(std::fs::read(dir.join(".git/index")).unwrap(), index);
        assert_eq!(
            std::fs::read(dir.join(path)).unwrap(),
            b"CURRENT-WORKTREE\n"
        );
        // The same path can also still be untracked locally. Git's generic
        // tree/worktree diff would omit those on-disk bytes, so refuse.
        fixture::git(&dir, &["rm", "-q", "--cached", "-f", "--", path]);
        let unstaged_index = std::fs::read(dir.join(".git/index")).unwrap();
        for side in ["before", "after"] {
            let error = stash_diff_request(&state, &json!({ "file": file, "withLocal": side }))
                .await
                .unwrap_err();
            assert!(
                error.message.contains("local file is untracked"),
                "{error:?}"
            );
        }
        assert_eq!(
            std::fs::read(dir.join(".git/index")).unwrap(),
            unstaged_index
        );
        assert_eq!(
            std::fs::read(dir.join(path)).unwrap(),
            b"CURRENT-WORKTREE\n"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stash_local_diff_refuses_symlink_and_fifo_without_git_mutation() {
        use crate::handlers::test_support as fixture;
        use std::os::unix::fs::{symlink, FileTypeExt};

        let mut cleanup = fixture::Cleanup::new();
        let dir = cleanup.repo("stash-local-metadata");
        fixture::write(&dir, "a.txt", "stored file\n");
        fixture::git(&dir, &["stash", "push", "-q", "-m", "metadata"]);
        let hash = fixture::git(&dir, &["rev-parse", "stash@{0}"]);
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let files = state
            .commit
            .lock()
            .await
            .stash_files(&root, hash.trim())
            .await
            .unwrap();
        let file = files.iter().find(|file| file.path == "a.txt").unwrap();
        let params = json!({ "file": file, "withLocal": "before" });
        let refs = fixture::git(&dir, &["show-ref"]);
        let objects = fixture::git(&dir, &["count-objects", "-v"]);
        let index = std::fs::read(dir.join(".git/index")).unwrap();
        let path = dir.join("a.txt");
        std::fs::remove_file(&path).unwrap();
        assert!(
            stash_diff_request(&state, &params).await.is_ok(),
            "true absence is a valid deletion"
        );
        let missing = Path::new("no-such-target");
        symlink(missing, &path).unwrap();
        let error = stash_diff_request(&state, &params).await.unwrap_err();
        assert!(error.message.contains("regular local file"), "{error:?}");
        assert_eq!(std::fs::read_link(&path).unwrap(), missing);

        std::fs::remove_file(&path).unwrap();
        let existing = dir.join("regular-target.txt");
        std::fs::write(&existing, b"leave this target alone").unwrap();
        symlink("regular-target.txt", &path).unwrap();
        assert!(stash_diff_request(&state, &params)
            .await
            .unwrap_err()
            .message
            .contains("regular local file"));
        assert_eq!(
            std::fs::read(&existing).unwrap(),
            b"leave this target alone"
        );
        std::fs::remove_file(&path).unwrap();
        assert!(std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success());
        assert!(stash_diff_request(&state, &params)
            .await
            .unwrap_err()
            .message
            .contains("regular local file"));
        assert!(std::fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_fifo());
        assert_eq!(fixture::git(&dir, &["show-ref"]), refs);
        assert_eq!(fixture::git(&dir, &["count-objects", "-v"]), objects);
        assert_eq!(std::fs::read(dir.join(".git/index")).unwrap(), index);
    }

    #[tokio::test]
    async fn renamed_stash_diff_opens_only_the_provable_new_local_side() {
        use crate::handlers::test_support as fixture;
        let mut cleanup = fixture::Cleanup::new();
        let dir = cleanup.repo("stash-renamed-single-path");
        fixture::git(&dir, &["mv", "a.txt", "new.txt"]);
        fixture::git(&dir, &["stash", "push", "-q", "-m", "rename"]);
        let hash = fixture::git(&dir, &["rev-parse", "stash@{0}"]);
        fixture::write(&dir, "new.txt", "CURRENT-NEW-PATH\n");
        fixture::commit_all(&dir, "created new path in current checkout");
        fixture::write(&dir, "a.txt", "UNRELATED-OLD-PATH\n");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        let files = state
            .commit
            .lock()
            .await
            .stash_files(&root, hash.trim())
            .await
            .unwrap();
        let file = files.iter().find(|entry| entry.path == "new.txt").unwrap();
        assert_eq!(file.old_path.as_deref(), Some("a.txt"));

        for side in [None, Some("before")] {
            let mut params = json!({ "file": file });
            if let Some(side) = side {
                params["withLocal"] = json!(side);
            }
            let error = stash_diff_request(&state, &params).await.unwrap_err();
            assert!(
                error.message.contains("separate old and new paths"),
                "{error:?}"
            );
        }
        let source = crate::handlers::repo::read_file_at(&state, &root, &file.path, None)
            .await
            .unwrap();
        assert_eq!(source.content.as_deref(), Some("CURRENT-NEW-PATH\n"));
        let request = stash_diff_request(&state, &json!({ "file": file, "withLocal": "after" }))
            .await
            .unwrap();
        assert_eq!(request.path, "new.txt");
        assert!(request.old_path.is_none());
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
        assert_eq!(lines, ["hello", "CURRENT-NEW-PATH"]);
        assert_eq!(
            std::fs::read(dir.join("a.txt")).unwrap(),
            b"UNRELATED-OLD-PATH\n"
        );
    }

    #[tokio::test]
    async fn stash_delete_confirms_immutable_target_and_rejects_stale_scopes() {
        use crate::handlers::test_support as fixture;
        let mut cleanup = fixture::Cleanup::new();
        let a = cleanup.repo("stash-delete-a");
        let b = cleanup.repo("stash-delete-b");
        let stash = |repo: &Path, marker: &str| {
            fixture::write(repo, "a.txt", &format!("{marker}\n"));
            fixture::git(repo, &["stash", "push", "-q", "-m", "same title"]);
            fixture::git(repo, &["rev-parse", "stash@{0}"])
                .trim()
                .to_owned()
        };
        let order = |repo: &Path| {
            fixture::git(repo, &["stash", "list", "--format=%H"])
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let state = test_state();
        let ar = a.canonicalize().unwrap().to_string_lossy().into_owned();
        let br = b.canonicalize().unwrap().to_string_lossy().into_owned();
        crate::handlers::app::open_repo(&state, &ar).await.unwrap();
        crate::handlers::app::open_repo(&state, &br).await.unwrap();
        crate::handlers::app::set_active_repo(&state, &br).unwrap();
        let _b_old = stash(&b, "B oldest");
        let _b_tip = stash(&b, "B newest");
        let clicked = stash(&a, "A clicked");
        let shifted = stash(&a, "A pushed while menu was stale");
        assert_eq!(
            fixture::git(&a, &["rev-parse", "stash@{0}"]).trim(),
            shifted
        );
        assert_ne!(shifted, clicked);
        let drop = prepare_stash_delete(&state, &ar, Some(&clicked))
            .await
            .unwrap();
        assert_eq!(drop.root, ar);
        assert_eq!(drop.reference.as_deref(), Some("stash@{1}"));
        let details = drop.props["details"].as_str().unwrap();
        assert!(details.contains(&clicked));
        assert!(!details.contains(&shifted));
        assert!(drop.props["message"]
            .as_str()
            .unwrap()
            .contains(&format!("1 stash(es) from {ar}")));
        assert!(prepare_stash_delete(&state, &ar, Some("stash@{0}"))
            .await
            .is_err());
        assert!(prepare_stash_delete(&state, &br, Some(&clicked))
            .await
            .is_err());

        let a_before = order(&a);
        let b_before = order(&b);
        let cancel = json!({ "button": "Cancel" });
        let yes = json!({ "button": "Delete" });
        assert!(!finish_stash_delete(&state, &drop, Some(&cancel))
            .await
            .unwrap());
        assert!(!finish_stash_delete(&state, &drop, None).await.unwrap());
        assert_eq!(order(&a), a_before);
        assert_eq!(order(&b), b_before);

        let newly_added = stash(&a, "A changed after confirmation was shown");
        let after_external = order(&a);
        assert!(finish_stash_delete(&state, &drop, Some(&yes))
            .await
            .is_err());
        assert_eq!(order(&a), after_external);
        assert_eq!(order(&b), b_before);

        let drop = prepare_stash_delete(&state, &ar, Some(&clicked))
            .await
            .unwrap();
        assert!(finish_stash_delete(&state, &drop, Some(&yes))
            .await
            .unwrap());
        assert_eq!(order(&a), [newly_added, shifted.clone()]);
        assert_eq!(order(&b), b_before);

        crate::handlers::app::set_active_repo(&state, &ar).unwrap();
        let clear = prepare_stash_delete(&state, &br, None).await.unwrap();
        assert!(clear.props["message"]
            .as_str()
            .unwrap()
            .contains(&format!("2 stash(es) from {br}")));
        assert!(!finish_stash_delete(&state, &clear, Some(&cancel))
            .await
            .unwrap());
        assert_eq!(order(&b), b_before);
        let a_final = order(&a);
        stash(&b, "B changed after confirm opened");
        let b_changed = order(&b);
        assert!(finish_stash_delete(&state, &clear, Some(&yes))
            .await
            .is_err());
        assert_eq!(order(&b), b_changed);
        let clear = prepare_stash_delete(&state, &br, None).await.unwrap();
        assert!(finish_stash_delete(&state, &clear, Some(&yes))
            .await
            .unwrap());
        assert!(order(&b).is_empty());
        assert_eq!(order(&a), a_final);

        fixture::git(&a, &["stash", "store", "-m", "same title", &shifted]);
        let duplicated = order(&a);
        assert_eq!(
            duplicated.iter().filter(|hash| *hash == &shifted).count(),
            2
        );
        assert!(prepare_stash_delete(&state, &ar, Some(&shifted))
            .await
            .is_err());
        assert_eq!(order(&a), duplicated);
    }

    #[tokio::test]
    async fn stash_row_apply_and_pop_use_immutable_targets_in_two_repos() {
        use crate::handlers::test_support as fixture;
        let mut cleanup = fixture::Cleanup::new();
        let a = cleanup.repo("stash-row-a");
        let b = cleanup.repo("stash-row-b");
        let stash = |repo: &Path, marker: &str| {
            fixture::write(repo, "a.txt", &format!("{marker}\n"));
            fixture::git(repo, &["stash", "push", "-q", "-m", "same title"]);
            fixture::git(repo, &["rev-parse", "stash@{0}"])
                .trim()
                .to_owned()
        };
        let order = |repo: &Path| {
            fixture::git(repo, &["stash", "list", "--format=%H"])
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let selected = stash(&a, "A ORIGINAL SELECTED");
        let newer = stash(&a, "A OTHER STASH NOW AT THE SELECTED ORDINAL");
        let b_selected = stash(&b, "B OTHER REPOSITORY STASH");
        fixture::write(&b, "a.txt", "B INDEPENDENT WORKTREE\n");
        let root = a.canonicalize().unwrap().to_string_lossy().into_owned();
        let other = b.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        crate::handlers::app::open_repo(&state, &other)
            .await
            .unwrap();
        crate::handlers::app::set_active_repo(&state, &other).unwrap();
        let refs = order(&a);
        assert!(apply_stash_row(&state, &root, "stash@{0}", false, false)
            .await
            .is_err());
        assert!(apply_stash_row(&state, &other, &selected, false, false)
            .await
            .is_err());
        assert_eq!(order(&a), refs);
        let outcome = apply_stash_row(&state, &root, &selected, false, false)
            .await
            .unwrap();
        assert!(outcome.ok, "{outcome:?}");
        assert_eq!(order(&a), refs);
        assert_eq!(
            std::fs::read(a.join("a.txt")).unwrap(),
            b"A ORIGINAL SELECTED\n"
        );

        // Simulate a changed stack after Apply completed, without modifying
        // the worktree. The finish path must only attempt a drop, never
        // re-apply the already landed changes or delete from a changed list.
        let repo = state.repos.get(&root).unwrap();
        repo.refresh_checked().await.unwrap();
        let snapshot = repo.stashes();
        let reference = snapshot
            .iter()
            .find(|item| item.hash == selected)
            .unwrap()
            .ref_name
            .clone();
        fixture::git(&a, &["stash", "store", "-m", "same title", &selected]);
        let stacked = order(&a);
        assert_eq!(stacked.iter().filter(|hash| *hash == &selected).count(), 2);
        let partial = {
            let commit = state.commit.lock().await;
            finish_applied_stash_pop(&commit, &repo, &root, &snapshot, &reference, outcome).await
        };
        let message = require_stash_applied(&partial).unwrap_err().message;
        assert!(
            message.contains("Changes were applied") && message.contains("Do not retry Pop"),
            "{message}"
        );
        assert_eq!(order(&a), stacked);
        assert_eq!(
            std::fs::read(a.join("a.txt")).unwrap(),
            b"A ORIGINAL SELECTED\n"
        );
        assert!(apply_stash_row(&state, &root, &selected, true, false)
            .await
            .is_err());
        fixture::git(&a, &["stash", "drop", "--quiet", "stash@{0}"]);
        assert_eq!(order(&a), refs);

        fixture::write(&a, "a.txt", "A INDEPENDENT LOCAL BLOCKER\n");
        let outcome = apply_stash_row(&state, &root, &selected, true, false)
            .await
            .unwrap();
        assert!(require_stash_applied(&outcome).is_err(), "{outcome:?}");
        assert_eq!(order(&a), refs);
        assert_eq!(
            std::fs::read(a.join("a.txt")).unwrap(),
            b"A INDEPENDENT LOCAL BLOCKER\n"
        );
        fixture::git(&a, &["restore", "--worktree", "--", "a.txt"]);

        let outcome = apply_stash_row(&state, &root, &selected, true, false)
            .await
            .unwrap();
        assert!(outcome.ok, "{outcome:?}");
        assert_eq!(order(&a), [newer]);
        assert_eq!(order(&b), [b_selected]);
        assert_eq!(
            std::fs::read(a.join("a.txt")).unwrap(),
            b"A ORIGINAL SELECTED\n"
        );
        assert_eq!(
            std::fs::read(b.join("a.txt")).unwrap(),
            b"B INDEPENDENT WORKTREE\n"
        );
    }

    #[tokio::test]
    async fn unstash_submit_applies_pops_and_branches_exact_oid_after_ordinal_reshuffle() {
        use crate::handlers::test_support as fixture;
        let a = fixture::init_repo("unstash-write-a");
        let b = fixture::init_repo("unstash-write-b");
        let root_a = a.canonicalize().unwrap().to_string_lossy().into_owned();
        let root_b = b.canonicalize().unwrap().to_string_lossy().into_owned();
        fixture::write(&a, "staged.txt", "base staged\n");
        fixture::git(&a, &["add", "--", "staged.txt"]);
        fixture::git(&a, &["commit", "-q", "-m", "Staging fixture"]);
        let base = fixture::git(&a, &["rev-parse", "HEAD"]);
        let stash_order =
            |repo: &std::path::Path| fixture::git(repo, &["stash", "list", "--format=%H"]);
        fixture::write(&a, "a.txt", "A selected worktree\n");
        fixture::write(&a, "staged.txt", "A selected staged\n");
        fixture::git(&a, &["add", "--", "staged.txt"]);
        fixture::git(&a, &["stash", "push", "-q", "-m", "same title"]);
        let target = fixture::git(&a, &["rev-parse", "stash@{0}"])
            .trim()
            .to_owned();
        fixture::write(&a, "a.txt", "A new ordinal zero\n");
        fixture::git(&a, &["stash", "push", "-q", "-m", "same title"]);
        let newer = fixture::git(&a, &["rev-parse", "stash@{0}"])
            .trim()
            .to_owned();
        fixture::git(
            &a,
            &["commit", "-q", "--allow-empty", "-m", "After the stashes"],
        );
        fixture::write(&b, "a.txt", "B unrelated stash\n");
        fixture::git(&b, &["stash", "push", "-q", "-m", "same title"]);
        fixture::write(&b, "a.txt", "B independent worktree\n");
        let stack_b = stash_order(&b);
        let head_b = fixture::git(&b, &["rev-parse", "HEAD"]);
        let index_b = fixture::git(&b, &["ls-files", "-s"]);
        let state = test_state();
        for root in [&root_a, &root_b] {
            crate::handlers::app::open_repo(&state, root).await.unwrap();
        }
        crate::handlers::app::set_active_repo(&state, &root_b).unwrap();
        let submit = |root: &str, hash: &str, pop: bool, branch: &str| json!({"root":root,"ref":hash,"pop":pop,"reinstateIndex":true,"branch":branch});
        let exact = |pop, branch| submit(&root_a, &target, pop, branch);
        let before = stash_order(&a);
        assert_eq!(before.lines().collect::<Vec<_>>(), [&newer, &target]);
        for payload in [
            submit(&root_a, "stash@{0}", false, ""),
            submit(&root_a, "stash@{0}", true, ""),
            submit(&root_a, "stash@{0}", false, "wrong-ordinal"),
            submit(&root_b, &target, true, ""),
            submit(&root_b, &target, false, "wrong-repo"),
        ] {
            assert!(submit_unstash(&state, &payload).await.is_err());
        }
        assert_eq!(stash_order(&a), before);
        assert!(fixture::git(&a, &["status", "--porcelain"]).is_empty());
        assert!(fixture::git(&a, &["branch", "--list", "wrong-ordinal"]).is_empty());
        assert!(fixture::git(&b, &["branch", "--list", "wrong-repo"]).is_empty());

        submit_unstash(&state, &exact(false, "")).await.unwrap();
        assert_eq!(stash_order(&a), before);
        assert_eq!(
            fixture::git(&a, &["show", ":staged.txt"]),
            "A selected staged\n"
        );
        assert_eq!(
            std::fs::read(a.join("a.txt")).unwrap(),
            b"A selected worktree\n"
        );
        assert_eq!(
            fixture::git(&a, &["diff", "--cached", "--name-only"]).trim(),
            "staged.txt"
        );
        fixture::git(
            &a,
            &[
                "restore",
                "--source=HEAD",
                "--staged",
                "--worktree",
                "--",
                ".",
            ],
        );
        fixture::write(&a, "a.txt", "A independent blocker\n");
        assert!(submit_unstash(&state, &exact(true, "")).await.is_err());
        assert_eq!(stash_order(&a), before);
        assert_eq!(
            std::fs::read(a.join("a.txt")).unwrap(),
            b"A independent blocker\n"
        );
        fixture::git(&a, &["restore", "--worktree", "--", "a.txt"]);
        submit_unstash(&state, &exact(true, "")).await.unwrap();
        assert_eq!(stash_order(&a).trim(), newer);
        assert_eq!(
            std::fs::read(a.join("a.txt")).unwrap(),
            b"A selected worktree\n"
        );
        assert!(submit_unstash(&state, &exact(false, "gone")).await.is_err());
        assert!(fixture::git(&a, &["branch", "--list", "gone"]).is_empty());
        fixture::git(
            &a,
            &[
                "restore",
                "--source=HEAD",
                "--staged",
                "--worktree",
                "--",
                ".",
            ],
        );

        // Reinsert the exact same fixture object, then put the decoy above it again.
        fixture::git(&a, &["stash", "drop", "-q", "stash@{0}"]);
        fixture::git(&a, &["stash", "store", "-m", "same title", &target]);
        fixture::git(&a, &["stash", "store", "-m", "same title", &newer]);
        assert_eq!(stash_order(&a), before);
        submit_unstash(&state, &exact(false, "restore-target"))
            .await
            .unwrap();
        assert_eq!(
            fixture::git(&a, &["branch", "--show-current"]).trim(),
            "restore-target"
        );
        assert_eq!(fixture::git(&a, &["rev-parse", "HEAD"]), base);
        assert_eq!(
            fixture::git(&a, &["show", ":staged.txt"]),
            "A selected staged\n"
        );
        assert_eq!(
            std::fs::read(a.join("a.txt")).unwrap(),
            b"A selected worktree\n"
        );
        assert_eq!(stash_order(&a).trim(), newer);
        assert_eq!(stash_order(&b), stack_b);
        assert_eq!(fixture::git(&b, &["rev-parse", "HEAD"]), head_b);
        assert_eq!(fixture::git(&b, &["ls-files", "-s"]), index_b);
        assert_eq!(
            std::fs::read(b.join("a.txt")).unwrap(),
            b"B independent worktree\n"
        );
    }

    #[tokio::test]
    async fn unstash_branch_partial_failure_explains_branch_change_and_retains_stash() {
        use crate::handlers::test_support as fixture;
        let a = fixture::init_repo("unstash-branch-partial");
        let root = a.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        fixture::write(&a, "a.txt", "saved tracked change\n");
        fixture::write(&a, "blocking.txt", "saved untracked change\n");
        fixture::git(&a, &["stash", "push", "-q", "-u", "-m", "partial"]);
        let target = fixture::git(&a, &["rev-parse", "stash@{0}"])
            .trim()
            .to_owned();
        fixture::write(&a, "blocking.txt", "independent local bytes\n");
        let error = submit_unstash(
            &state,
            &json!({"root":root,"ref":target,"branch":"partial-branch"}),
        )
        .await
        .unwrap_err();
        assert!(
            error
                .message
                .contains("Check the current branch and working tree"),
            "{error:?}"
        );
        assert!(
            error.message.contains("The stash was not removed"),
            "{error:?}"
        );
        assert_eq!(
            fixture::git(&a, &["branch", "--show-current"]).trim(),
            "partial-branch"
        );
        assert_eq!(
            fixture::git(&a, &["stash", "list", "--format=%H"]).trim(),
            target
        );
        assert_eq!(
            std::fs::read(a.join("a.txt")).unwrap(),
            b"saved tracked change\n"
        );
        assert_eq!(
            std::fs::read(a.join("blocking.txt")).unwrap(),
            b"independent local bytes\n"
        );
    }

    #[tokio::test]
    async fn unstash_branch_rejects_invalid_and_dynamic_names_without_changes() {
        use crate::handlers::test_support as fixture;
        let a = fixture::init_repo("unstash-branch-invalid-name");
        let root = a.canonicalize().unwrap().to_string_lossy().into_owned();
        let current = fixture::git(&a, &["branch", "--show-current"])
            .trim()
            .to_owned();
        fixture::git(&a, &["checkout", "-q", "-b", "previous-separate-name"]);
        fixture::git(&a, &["checkout", "-q", &current]);
        fixture::git(&a, &["branch", "-D", "previous-separate-name"]);
        assert_eq!(
            fixture::git(&a, &["check-ref-format", "--branch", "@{-1}"]).trim(),
            "previous-separate-name"
        );
        fixture::write(&a, "a.txt", "saved change\n");
        fixture::git(&a, &["stash", "push", "-q", "-m", "stashed"]);
        let target = fixture::git(&a, &["rev-parse", "stash@{0}"])
            .trim()
            .to_owned();
        let snapshot = || {
            (
                fixture::git(&a, &["for-each-ref", "--format=%(refname):%(objectname)"]),
                fixture::git(&a, &["ls-files", "-s"]),
                fixture::git(&a, &["branch", "--show-current"]),
                std::fs::read(a.join("a.txt")).unwrap(),
            )
        };
        let before = snapshot();
        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();
        for name in ["@{-1}", "--help", "bad..name", "HEAD", ""] {
            let error = branch_stash_row(&state, &root, &target, name)
                .await
                .unwrap_err();
            assert!(
                error.message.contains("Enter a valid literal branch name"),
                "{name}: {error:?}"
            );
            assert_eq!(snapshot(), before, "{name}");
        }
    }

    #[tokio::test]
    async fn unstash_view_pins_selected_hash_and_repo_after_the_stack_changes() {
        use crate::handlers::test_support as fixture;
        let a = fixture::init_repo("unstash-view-a");
        let b = fixture::init_repo("unstash-view-b");
        let root_a = a.canonicalize().unwrap().to_string_lossy().into_owned();
        let root_b = b.canonicalize().unwrap().to_string_lossy().into_owned();
        let stash = |repo: &std::path::Path, bytes: &str| {
            fixture::write(repo, "a.txt", bytes);
            fixture::git(repo, &["stash", "push", "-q", "-m", "identical title"]);
            fixture::git(repo, &["rev-parse", "stash@{0}"])
                .trim()
                .to_owned()
        };
        let target = stash(&a, "A selected change\n");
        let other = stash(&b, "B different change\n");
        let newest = stash(&a, "A new ordinal zero\n");
        assert_ne!(target, newest);
        assert_ne!(target, other);
        assert_eq!(fixture::git(&a, &["rev-parse", "stash@{0}"]).trim(), newest);

        let state = test_state();
        for root in [&root_a, &root_b] {
            crate::handlers::app::open_repo(&state, root).await.unwrap();
        }
        crate::handlers::app::set_active_repo(&state, &root_b).unwrap();
        let head = fixture::git(&a, &["rev-parse", "HEAD"]);
        let stack_a = fixture::git(&a, &["stash", "list", "--format=%H"]);
        let stack_b = fixture::git(&b, &["stash", "list", "--format=%H"]);
        let index_a = fixture::git(&a, &["ls-files", "-s"]);
        let index_b = fixture::git(&b, &["ls-files", "-s"]);
        let bytes_a = std::fs::read(a.join("a.txt")).unwrap();
        let bytes_b = std::fs::read(b.join("a.txt")).unwrap();

        let props = unstash_open_props(&state, &root_a, &target).await.unwrap();
        assert_eq!(props["root"], root_a);
        assert_eq!(props["hash"], target);
        assert_eq!(props["stashes"][0]["hash"], newest);
        assert_eq!(props["stashes"][1]["hash"], target);
        assert_eq!(props["stashes"][1]["ref"], "stash@{1}");
        assert!(unstash_open_props(&state, &root_b, &target).await.is_err());
        assert!(unstash_open_props(&state, &root_a, "stash@{0}")
            .await
            .is_err());

        let files = unstash_view_files(&state, &root_a, &target).await.unwrap();
        let request = stash_view_request(&root_a, &files).unwrap().unwrap();
        assert_eq!(request.repo_root, root_a);
        assert_eq!(request.path, "a.txt");
        assert_eq!(request.after.as_deref(), Some(target.as_str()));
        assert_eq!(
            request.before.as_deref(),
            Some(format!("{target}^1").as_str())
        );
        assert_eq!(
            fixture::git(&a, &["rev-parse", request.before.as_deref().unwrap()]),
            head
        );
        assert_eq!(
            fixture::git(&a, &["show", &format!("{target}:a.txt")]).trim(),
            "A selected change"
        );

        for (root, value) in [
            (&root_a, "stash@{0}"),
            (&root_a, "HEAD"),
            (&root_b, target.as_str()),
        ] {
            assert!(unstash_view_files(&state, root, value).await.is_err());
        }
        assert_eq!(fixture::git(&a, &["stash", "list", "--format=%H"]), stack_a);
        assert_eq!(fixture::git(&b, &["stash", "list", "--format=%H"]), stack_b);
        assert_eq!(fixture::git(&a, &["ls-files", "-s"]), index_a);
        assert_eq!(fixture::git(&b, &["ls-files", "-s"]), index_b);
        assert_eq!(std::fs::read(a.join("a.txt")).unwrap(), bytes_a);
        assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), bytes_b);

        fixture::git(&a, &["stash", "store", "-m", "identical title", &target]);
        let duplicate = unstash_open_props(&state, &root_a, &target)
            .await
            .unwrap_err();
        assert!(duplicate.message.contains("more than once"));
        fixture::git(&a, &["stash", "drop", "-q", "stash@{0}"]);
        fixture::git(&a, &["stash", "drop", "-q", "stash@{1}"]);
        let gone = unstash_open_props(&state, &root_a, &target)
            .await
            .unwrap_err();
        assert!(gone.message.contains("no longer available"));
        assert_eq!(fixture::git(&a, &["rev-parse", "stash@{0}"]).trim(), newest);
    }

    /// The Unstash dialog's `list` / `drop` / `clear` / `view` methods run
    /// against the real repository and return the updated stash list.
    #[tokio::test]
    async fn unstash_dialog_methods_drive_the_stash_list() {
        let dir = crate::handlers::test_support::init_repo("unstash-methods");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        crate::handlers::test_support::write(&dir, "a.txt", "changed\n");
        crate::handlers::test_support::git(&dir, &["stash", "push", "-q", "-m", "wip"]);

        let state = test_state();
        crate::handlers::app::open_repo(&state, &root)
            .await
            .unwrap();

        let list = stash_list(&state, &root).await.unwrap();
        let stashes = list.as_array().unwrap();
        assert_eq!(stashes.len(), 1);
        let ref_name = stashes[0]["ref"].as_str().unwrap().to_string();
        let hash = stashes[0]["hash"].as_str().unwrap().to_string();
        assert_eq!(stashes[0]["message"], "wip");

        // `view` loads the files of the stash (no window in a headless test).
        let files = state
            .commit
            .lock()
            .await
            .stash_files(&root, &hash)
            .await
            .unwrap();
        assert!(files.iter().any(|f| f.path == "a.txt"));
        let request = stash_view_request(&root, &files)
            .unwrap()
            .expect("diff request");
        assert_eq!(request.path, "a.txt");

        let after_drop = stash_drop_and_list(&state, &root, &ref_name).await.unwrap();
        assert!(after_drop.as_array().unwrap().is_empty());
        // A second stash can be cleared in bulk.
        crate::handlers::test_support::write(&dir, "a.txt", "again\n");
        crate::handlers::test_support::git(&dir, &["stash", "push", "-q", "-m", "again"]);
        assert_eq!(
            stash_list(&state, &root)
                .await
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(stash_clear_all(&state, &root).await.unwrap(), json!([]));
        assert!(stash_list(&state, &root)
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty());
    }
}

/// Stage-2 contract gate: every new command/event of this worktree must
/// collect and export TypeScript cleanly — zero type-name conflicts and zero
/// `bigint`s. The coordinator merges these into `lib.rs::specta_builder()`.
#[cfg(test)]
mod specta_contract {
    #[test]
    fn _check_specta_types() {
        use tauri_specta::{collect_commands, collect_events, Builder, ErrorHandlingMode};

        let builder = Builder::<tauri::Wry>::new()
            .error_handling(ErrorHandlingMode::Throw)
            .dangerously_cast_bigints_to_number()
            .disable_serde_phases()
            .commands(collect_commands![
                crate::handlers::commit::commit_ready,
                crate::handlers::commit::commit_refresh,
                crate::handlers::commit::commit_set_included,
                crate::handlers::commit::commit_set_included_exactly,
                crate::handlers::commit::commit_set_settings,
                crate::handlers::commit::commit_commit,
                crate::handlers::commit::commit_amend_message,
                crate::handlers::commit::commit_amend_candidates,
                crate::handlers::commit::commit_save_draft,
                crate::handlers::commit::commit_default_author,
                crate::handlers::commit::commit_identity,
                crate::handlers::commit::commit_set_options,
                crate::handlers::commit::commit_rollback,
                crate::handlers::commit::commit_add_to_vcs,
                crate::handlers::commit::commit_remove_from_vcs,
                crate::handlers::commit::commit_ignore,
                crate::handlers::commit::commit_delete_files,
                crate::handlers::commit::commit_new_changelist,
                crate::handlers::commit::commit_edit_changelist,
                crate::handlers::commit::commit_remove_changelist,
                crate::handlers::commit::commit_set_active_changelist,
                crate::handlers::commit::commit_move_to_changelist,
                crate::handlers::commit::commit_shelve,
                crate::handlers::commit::commit_shelve_silently,
                crate::handlers::commit::commit_unshelve,
                crate::handlers::commit::commit_unshelve_silently,
                crate::handlers::commit::commit_delete_shelves,
                crate::handlers::commit::commit_delete_shelf_files,
                crate::handlers::commit::commit_restore_shelves,
                crate::handlers::commit::commit_clean_shelves,
                crate::handlers::commit::commit_rename_shelf,
                crate::handlers::commit::commit_create_patch,
                crate::handlers::commit::commit_copy_patch,
                crate::handlers::commit::commit_import_patches,
                crate::handlers::commit::commit_shelf_diff,
                crate::handlers::commit::commit_shelf_compare_with_local,
                crate::handlers::commit::commit_shelf_create_patch,
                crate::handlers::commit::commit_shelf_copy_patch,
                crate::handlers::commit::commit_stash_changes,
                crate::handlers::commit::commit_stash_files,
                crate::handlers::commit::commit_stash_apply,
                crate::handlers::commit::commit_unstash_as,
                crate::handlers::commit::commit_stash_drop,
                crate::handlers::commit::commit_stash_clear,
                crate::handlers::commit::commit_stash_diff,
                crate::handlers::commit::commit_show_diff,
                crate::handlers::commit::commit_preview_diff,
                crate::handlers::commit::commit_open_source,
                crate::handlers::commit::commit_copy_path,
                crate::handlers::commit::commit_resolve_conflicts,
                crate::handlers::commit::commit_merge_conflict,
                crate::handlers::commit::commit_accept_yours,
                crate::handlers::commit::commit_accept_theirs,
                crate::handlers::commit::commit_revert_resolved,
                crate::handlers::commit::commit_operation,
                crate::handlers::log::log_open_tab,
                crate::handlers::log::log_close_tab,
                crate::handlers::log::log_open_diff,
                crate::handlers::log::log_open_blame,
                crate::handlers::log::log_pick_paths,
                crate::handlers::log::log_select_row,
                crate::handlers::log::log_action,
                crate::handlers::log::log_tab_call,
                crate::handlers::merge::merge_get_init,
                crate::handlers::merge::merge_progress,
                crate::handlers::merge::merge_flush_and_close,
                crate::handlers::merge::merge_save_settings,
                crate::handlers::merge::merge_compare,
                crate::handlers::dialog::dialog_cancel,
                crate::handlers::dialog::dialog_close,
                crate::handlers::dialog::dialog_submit,
                crate::handlers::dialog::dialog_method,
                crate::handlers::dialog::dialog_conflicts_open,
                crate::handlers::dialog::dialog_conflicts_accept,
                crate::handlers::dialog::dialog_conflicts_revert,
                crate::handlers::dialog::dialog_conflicts_resolve_automatically,
                crate::handlers::dialog::dialog_conflicts_accept_and_finish,
                crate::handlers::dialog::dialog_stash_list,
                crate::handlers::dialog::dialog_stash_drop,
                crate::handlers::dialog::dialog_stash_clear,
                crate::handlers::dialog::dialog_stash_view,
                crate::handlers::dialog::dialog_create_patch_browse_file,
                crate::handlers::dialog::dialog_create_patch_browse_dir,
                crate::handlers::dialog::dialog_rebase_commit_changes,
                crate::handlers::dialog::dialog_rebase_show_diff,
            ])
            .events(collect_events![
                crate::handlers::commit::CommitStateEvent,
                crate::handlers::log::LogRefreshEvent,
                crate::handlers::log::LogSelectCommitEvent,
                crate::handlers::log::LogSettingsEvent,
                crate::handlers::log::LogLoadingEvent,
                crate::handlers::log::LogSignatureEvent,
                crate::handlers::log::LogOptionsChangedEvent,
                crate::handlers::log::LogFiltersResetEvent,
                crate::handlers::merge::MergeCloseRequestedEvent,
                crate::handlers::dialog::DialogRowsEvent,
                crate::dialog_host::AppDialogOpenEvent,
                crate::dialog_host::AppDialogCloseEvent,
                crate::menu::AppMenuEvent,
            ]);

        // Export to a scratch file outside the repository (Stage 2 must not
        // touch `web/src/types/bindings.ts`).
        let path = std::env::temp_dir().join(format!(
            "stage2-workbench-bindings-{}.ts",
            std::process::id()
        ));
        builder
            .export(specta_typescript::Typescript::default(), &path)
            .expect("Stage 2 typed contract must export TypeScript cleanly");
        let generated = std::fs::read_to_string(&path).expect("read generated bindings");
        let _ = std::fs::remove_file(&path);

        assert!(
            !generated.contains("bigint"),
            "bindings.ts must never contain bigint"
        );
        assert!(
            generated.contains("export const commands ="),
            "commands must be exported"
        );
        assert!(
            generated.contains("export const events ="),
            "events must be exported"
        );

        // Zero type-name conflicts: every `export type NAME` is unique.
        let mut names = std::collections::BTreeSet::new();
        for line in generated.lines() {
            let Some(rest) = line.strip_prefix("export type ") else {
                continue;
            };
            let name = rest
                .split(|c: char| c == ' ' || c == '=' || c == '<')
                .next()
                .unwrap_or("");
            if !name.is_empty() {
                assert!(
                    names.insert(name.to_string()),
                    "duplicate exported type name `{name}`"
                );
            }
        }
    }
}

/// The typed Stage-2 params must serialize to exactly the camelCase keys the
/// legacy `dispatch` reads (otherwise path validation / cancellation would
/// silently change), and the typed results must parse its `Value` shapes.
#[cfg(test)]
mod typed_wire_tests {
    use super::*;

    #[test]
    fn typed_commit_params_serialize_to_the_legacy_wire_keys() {
        let patch: CommitSettingsPatch = serde_json::from_value(json!({
            "groupByDirectory": true,
            "doubleClick": "source",
        }))
        .unwrap();
        let value = serde_json::to_value(&patch).unwrap();
        assert_eq!(
            value,
            json!({ "groupByDirectory": true, "doubleClick": "source" })
        );

        let mut settings: CommitViewSettings = serde_json::from_value(json!({
            "groupByDirectory": false,
            "groupByRepository": true,
            "showIgnored": false,
            "doubleClick": "diff",
            "showDiffPreview": false,
            "showRecycledShelves": false,
        }))
        .unwrap();
        apply_view_settings_patch(&mut settings, &value);
        assert!(settings.group_by_directory);
        assert_eq!(settings.double_click, DoubleClickAction::Source);

        let opts = serde_json::to_value(&CommitOptionsPatch {
            author: Some("A".into()),
            sign_off: Some(true),
            extra_move_commit: None,
        })
        .unwrap();
        assert_eq!(opts, json!({ "author": "A", "signOff": true }));

        let params = serde_json::to_value(&CommitParams {
            message: Some("m".into()),
            amend: None,
            amend_hash: None,
            amend_root: None,
            expected_amend_head: None,
            expected_amend_branch: None,
            keys: vec!["k".into()],
            push: Some(true),
            no_verify: None,
            retry_token: None,
        })
        .unwrap();
        assert_eq!(
            params,
            json!({ "message": "m", "keys": ["k"], "push": true })
        );
    }

    #[test]
    fn typed_commit_stash_file_matches_the_core_dto() {
        let file = CommitStashFile {
            root: "/repo".into(),
            path: "a.txt".into(),
            old_path: None,
            status: rebased_types::ChangeStatus::Modified,
            left: "LEFT".into(),
            right: "RIGHT".into(),
        };
        let value = serde_json::to_value(&file).unwrap();
        let parsed: rebased_core::commit::stash::StashFile = serde_json::from_value(value).unwrap();
        assert_eq!(parsed.root, "/repo");
        assert_eq!(parsed.path, "a.txt");
        assert_eq!(parsed.left, "LEFT");
        assert_eq!(parsed.right, "RIGHT");
    }

    #[test]
    fn typed_commit_results_parse_the_legacy_shapes() {
        let commit: CommitResult =
            parse_result(json!({ "ok": true, "error": null, "hookFailed": false })).unwrap();
        assert!(commit.ok);
        assert_eq!(commit.error, None);
        assert!(!commit.hook_failed);

        let merge: CommitMergeConflictResult = parse_result(json!({ "sessionId": "s-1" })).unwrap();
        assert_eq!(merge.session_id, "s-1");

        let reverted: CommitRevertResolvedResult = parse_result(json!({ "reverted": 3 })).unwrap();
        assert_eq!(reverted.reverted, 3);

        let apply: CommitStashApplyResult = parse_result(json!({
            "ok": false, "conflicts": true, "error": "conflict"
        }))
        .unwrap();
        assert!(!apply.ok && apply.conflicts);
        assert_eq!(apply.error.as_deref(), Some("conflict"));

        let candidate: CommitAmendCandidate = parse_result(json!({
            "hash": "h", "subject": "s", "author": "a", "date": 123, "root": "/r"
        }))
        .unwrap();
        assert_eq!(candidate.date, 123.0);
    }
}

#[cfg(test)]
mod add_scope_tests;
#[cfg(test)]
mod changelist_dialog_tests;
#[cfg(test)]
mod delete_confirmation_tests;
#[cfg(test)]
mod rollback_tests;
#[cfg(test)]
mod selection_tests;

#[cfg(test)]
#[path = "commit_shelf_clean_tests.rs"]
mod shelf_clean_tests;

#[cfg(test)]
#[path = "commit_local_patch_tests.rs"]
mod local_patch_tests;

#[cfg(test)]
#[path = "commit_shelf_view_tests.rs"]
mod shelf_view_tests;

#[cfg(test)]
#[path = "commit_shelf_cancel_shortcut_tests.rs"]
mod shelf_cancel_shortcut_tests;

#[cfg(test)]
mod refresh_resolve_tests;

#[cfg(test)]
mod toast_policy_tests {
    use super::missing_error_toast_title;

    #[test]
    fn untoasted_fire_commands_map_to_error_toast_titles() {
        for method in [
            "commit",
            "refresh",
            "removeFromVcs",
            "ignore",
            "unshelveSilently",
            "deleteShelves",
            "deleteShelfFiles",
            "restoreShelves",
            "copyPatch",
            "resolveConflicts",
            "shelve",
            "unshelve",
            "cleanShelves",
            "renameShelf",
            "createPatch",
            "newChangelist",
            "stashChanges",
            "showDiff",
            "previewDiff",
            "openSource",
            "setIncluded",
            "setSettings",
        ] {
            assert!(
                missing_error_toast_title(method).is_some(),
                "expected toast title for {method}"
            );
        }
    }

    #[test]
    fn already_toasted_or_draft_commands_do_not_duplicate_toasts() {
        for method in [
            "saveDraft",
            "setIncludedExactly",
            "addToVcs",
            "deleteFiles",
            "editChangelist",
            "removeChangelist",
            "setActiveChangelist",
            "moveToChangelist",
            "shelveSilently",
            "importPatches",
            "stashApply",
            "unstashAs",
            "stashDrop",
            "stashClear",
            "copyPath",
            "acceptYours",
            "acceptTheirs",
            "revertResolved",
            "operation",
            "rollback",
            "stashDiff",
            "shelfDiff",
            "shelfCompareWithLocal",
            "shelfCreatePatch",
            "shelfCopyPatch",
            "mergeConflict",
        ] {
            assert_eq!(
                missing_error_toast_title(method),
                None,
                "did not expect duplicate toast title for {method}"
            );
        }
    }
}
