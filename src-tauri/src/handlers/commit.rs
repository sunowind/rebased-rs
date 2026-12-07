//! `commit` namespace: Commit tool window, Shelf, Stash, changelists and the
//! file-level operations (p2-commit-web-summary.md §2.1).
//!
//! Dialog-driven methods follow the reference: the host opens the
//! `commit.*` dialog with the current selection as props, the webview
//! submits the final choice and the operation runs **before** the dialog
//! resolves (so a failure keeps the dialog open with the error strip).

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rebased_core::commit::stash::{StashFile, StashPushOptions};
use rebased_core::ops::engine::{self, RunOptions};
use rebased_core::ops::remote;
use rebased_types::{
    Change, CommitOptionsState, CommitViewSettings, CommitViewState, DoubleClickAction, ShelfInfo,
};
use serde_json::{json, Value};
use tauri::AppHandle;
use tauri::Manager;

use crate::dialog_host::{show_dialog, DialogMethods, DialogStep};
use crate::errors::{
    bool_field, invalid, not_found, str_field, str_list_field, to_json, unknown_method,
};
use crate::events;
use crate::handlers::dialog::{self, confirm_props};
use crate::handlers::ops::outcome_json;
use crate::handlers::{
    change_rows, changes_for_keys, open_external_path, require_open_repo,
    split_change_key, validate_repo_relative_path, write_clipboard,
};
use crate::rpc::RpcError;
use crate::windows::{self, DiffWindowRequest};
use crate::AppState;

/// Dispatches `commit.*`.
pub async fn dispatch(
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
            state.commit.lock().await.set_included_exactly(&keys)?;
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
            let identity = state.commit.lock().await.identity().await?;
            to_json(&identity)?
        }
        "setOptions" => {
            set_options(state, &params).await?;
            Value::Null
        }
        "rollback" => rollback(app, state, &params).await?,
        "addToVcs" => {
            let keys = str_list_field(&params, "keys");
            state.commit.lock().await.add_to_vcs(&keys).await?;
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
            state.commit.lock().await.delete_files(&keys)?;
            Value::Null
        }
        "newChangelist" => new_changelist(app, state, &params).await?,
        "editChangelist" => edit_changelist(app, state, &params).await?,
        "removeChangelist" => {
            let id = require_id(&params, "commit.removeChangelist")?;
            state.commit.lock().await.remove_changelist(&id)?;
            Value::Null
        }
        "setActiveChangelist" => {
            let id = require_id(&params, "commit.setActiveChangelist")?;
            state.commit.lock().await.set_active_changelist(&id)?;
            Value::Null
        }
        "moveToChangelist" => move_to_changelist(state, &params).await?,
        "shelve" => shelve(app, state, &params).await?,
        "shelveSilently" => {
            let keys = str_list_field(&params, "keys");
            state.commit.lock().await.shelve_silently(&keys).await?;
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
        "cleanShelves" => clean_shelves(app, state).await?,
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
        "importPatches" => import_patches(app, state).await?,
        "shelfDiff" => shelf_diff(app, state, &params, false).await?,
        "shelfCompareWithLocal" => shelf_diff(app, state, &params, true).await?,
        "shelfCreatePatch" => shelf_patch(app, state, &params, false).await?,
        "shelfCopyPatch" => shelf_patch(app, state, &params, true).await?,
        "stashChanges" => stash_changes(app, state).await?,
        "stashFiles" => {
            let root = str_field(&params, "root")
                .ok_or_else(|| invalid("commit.stashFiles requires a root"))?;
            let hash = str_field(&params, "hash")
                .ok_or_else(|| invalid("commit.stashFiles requires a hash"))?;
            let files = state.commit.lock().await.stash_files(&root, &hash).await?;
            to_json(&files)?
        }
        "stashApply" => {
            let root = str_field(&params, "root")
                .ok_or_else(|| invalid("commit.stashApply requires a root"))?;
            let ref_name = str_field(&params, "ref")
                .ok_or_else(|| invalid("commit.stashApply requires a ref"))?;
            let outcome = state
                .commit
                .lock()
                .await
                .stash_apply(&root, &ref_name, bool_field(&params, "pop"), bool_field(&params, "reinstateIndex"))
                .await?;
            if let Some(repo) = state.repos.get(&root) {
                let _ = repo.refresh().await;
            }
            to_json(&outcome)?
        }
        "unstashAs" => unstash_as(app, state, &params).await?,
        "stashDrop" => {
            let root = str_field(&params, "root")
                .ok_or_else(|| invalid("commit.stashDrop requires a root"))?;
            let ref_name = str_field(&params, "ref")
                .ok_or_else(|| invalid("commit.stashDrop requires a ref"))?;
            state.commit.lock().await.stash_drop(&root, &ref_name).await?;
            Value::Null
        }
        "stashClear" => {
            let root = str_field(&params, "root")
                .ok_or_else(|| invalid("commit.stashClear requires a root"))?;
            state.commit.lock().await.stash_clear(&root).await?;
            Value::Null
        }
        "stashDiff" => stash_diff(app, state, &params).await?,
        "showDiff" | "previewDiff" => show_diff(app, state, &params).await?,
        "openSource" => open_source(state, &params)?,
        "copyPath" => copy_path(app, state, &params).await?,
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
        "acceptYours" | "acceptTheirs" => {
            let keys = str_list_field(&params, "keys");
            let yours = method == "acceptYours";
            state.commit.lock().await.accept(&keys, yours).await?;
            Value::Null
        }
        "revertResolved" => {
            let keys = non_empty_list(&params, "keys");
            let count = state
                .commit
                .lock()
                .await
                .revert_resolved(keys.as_deref())
                .await?;
            json!({ "reverted": count })
        }
        "operation" => operation(app, state, &params).await?,
        other => return Err(unknown_method("commit", other)),
    };
    if is_mutating(method) {
        broadcast_state(app, state).await?;
    }
    Ok(value)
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

/// Broadcasts `commit` / `state` (p2-commit-web-summary.md §2.1).
pub async fn broadcast_state(app: &AppHandle, state: &AppState) -> Result<(), RpcError> {
    let snapshot = state.commit.lock().await.build_state().await?;
    events::emit_event(app, "commit", "state", to_json(&snapshot)?);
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

async fn commit(_app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let message = str_field(params, "message").unwrap_or_default();
    let amend = bool_field(params, "amend");
    let amend_hash = str_field(params, "amendHash");
    let keys = str_list_field(params, "keys");
    let push = bool_field(params, "push");
    // "Skip Hooks & Retry (--no-verify)" after a hook failure.
    let no_verify = bool_field(params, "noVerify");
    let outcome = {
        let mut commit = state.commit.lock().await;
        commit
            .commit_with_options(&message, amend, amend_hash.as_deref(), &keys, false, no_verify)
            .await?
    };
    if outcome.ok && push {
        push_current_branches(state).await?;
    }
    Ok(json!({
        "ok": outcome.ok,
        "error": outcome.error,
        "hookFailed": outcome.hook_failed
    }))
}

/// `Commit and Push`: pushes the current branch of every repository that has
/// a remote (the Push dialog stays a separate concern).
async fn push_current_branches(state: &AppState) -> Result<(), RpcError> {
    for repo in state.repos.repositories() {
        let root = repo.root().to_string_lossy().into_owned();
        let Some(branch) = repo.info().branch else {
            continue;
        };
        let remotes = match remote::list_remotes(&state.executor, repo.root()).await {
            Ok(list) => list,
            Err(_) => continue,
        };
        let Some(remote_name) = remote::default_remote(&remotes) else {
            continue;
        };
        let spec = remote::PushSpec {
            remote: remote_name,
            source: branch.clone(),
            target: branch,
            set_upstream: true,
            ..Default::default()
        };
        let _ = remote::push(&state.executor, Path::new(&root), &spec, &RunOptions::default())
            .await;
    }
    Ok(())
}

// ---------------------------------------------------------------- dialogs

async fn rollback(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let keys = crate::handlers::dialog::require_keys(params, "commit.rollback")?;
    let view = state.commit.lock().await.build_state().await?;
    let props = json!({
        "files": to_json(&changes_for_keys(&view, &keys))?,
        "selected": keys,
        "groupByDirectory": view.settings.group_by_directory,
    });
    let app_handle = app.clone();
    let fallback = keys.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let fallback = fallback.clone();
        async move {
            let keys = non_empty_list(&payload, "keys").unwrap_or(fallback);
            let delete_added = bool_field(&payload, "deleteAdded");
            let state = app.state::<AppState>();
            state
                .commit
                .lock()
                .await
                .rollback(&keys, delete_added)
                .await?;
            Ok(Value::Null)
        }
    });
    show_dialog(app, &state.dialogs, "commit.rollback", props, Some(methods)).await?;
    Ok(Value::Null)
}

async fn new_changelist(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
) -> Result<Value, RpcError> {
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
        async move {
            let name = str_field(&payload, "name")
                .ok_or_else(|| invalid("changelist name cannot be empty"))?;
            let comment = str_field(&payload, "comment");
            let make_active = payload
                .get("makeActive")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let state = app.state::<AppState>();
            let mut commit = state.commit.lock().await;
            commit.new_changelist(&name, comment.as_deref(), make_active, Some(&keys))?;
            Ok(Value::Null)
        }
    });
    show_dialog(app, &state.dialogs, "commit.changelist", props, Some(methods)).await?;
    Ok(Value::Null)
}

/// Props of `commit.changelist` in edit mode: the name list excludes the
/// edited changelist itself, so the dialog does not disable OK with a
/// duplicate-name error right after opening.
pub fn edit_changelist_props(view: &CommitViewState, id: &str) -> Result<Value, RpcError> {
    let list = view
        .changelists
        .iter()
        .find(|l| l.id == id)
        .ok_or_else(|| not_found(format!("changelist not found: {id}")))?;
    Ok(json!({
        "mode": "edit",
        "name": list.name,
        "comment": list.comment.clone().unwrap_or_default(),
        "makeActive": list.is_default,
        "existing": view
            .changelists
            .iter()
            .filter(|l| l.id != id)
            .map(|l| l.name.clone())
            .collect::<Vec<_>>(),
    }))
}

async fn edit_changelist(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
) -> Result<Value, RpcError> {
    let id = require_id(params, "commit.editChangelist")?;
    let view = state.commit.lock().await.build_state().await?;
    let props = edit_changelist_props(&view, &id)?;
    let app_handle = app.clone();
    let list_id = id.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let id = list_id.clone();
        async move {
            let name = str_field(&payload, "name")
                .ok_or_else(|| invalid("changelist name cannot be empty"))?;
            let comment = str_field(&payload, "comment");
            let make_active = payload
                .get("makeActive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let state = app.state::<AppState>();
            let mut commit = state.commit.lock().await;
            commit.edit_changelist(&id, &name, comment.as_deref())?;
            if make_active {
                commit.set_active_changelist(&id)?;
            }
            Ok(Value::Null)
        }
    });
    show_dialog(app, &state.dialogs, "commit.changelist", props, Some(methods)).await?;
    Ok(Value::Null)
}

async fn move_to_changelist(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let keys = str_list_field(params, "keys");
    let mut commit = state.commit.lock().await;
    let list_id = match str_field(params, "listId") {
        Some(id) => id,
        None => {
            // No picker dialog: move to the active changelist (IntelliJ's
            // default target of a drag without a list).
            let active = commit.changelists().active();
            to_json(active)?["id"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        }
    };
    if list_id.is_empty() {
        return Err(invalid("commit.moveToChangelist: no changelist available"));
    }
    commit.move_to_changelist(&keys, &list_id)?;
    Ok(Value::Null)
}

async fn shelve(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let keys = crate::handlers::dialog::require_keys(params, "commit.shelve")?;
    let view = state.commit.lock().await.build_state().await?;
    let files = changes_for_keys(&view, &keys);
    let props = json!({
        "files": to_json(&files)?,
        "selected": keys,
        "name": "",
        "groupByDirectory": view.settings.group_by_directory,
    });
    let app_handle = app.clone();
    let fallback_keys = keys.clone();
    let fallback_files = files.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let fallback_keys = fallback_keys.clone();
        let fallback_files = fallback_files.clone();
        async move {
            let keys = non_empty_list(&payload, "keys").unwrap_or(fallback_keys);
            let name = str_field(&payload, "name").unwrap_or_default();
            let changes = {
                let view = app.state::<AppState>().commit.lock().await.build_state().await?;
                let resolved = changes_for_keys(&view, &keys);
                if resolved.is_empty() {
                    fallback_files
                } else {
                    resolved
                }
            };
            if changes.is_empty() {
                return Err(invalid("commit.shelve: no files to shelve"));
            }
            app.state::<AppState>()
                .commit
                .lock()
                .await
                .shelve_changes(&changes, &name, true)
                .await?;
            Ok(Value::Null)
        }
    });
    show_dialog(app, &state.dialogs, "commit.shelve", props, Some(methods)).await?;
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
    let props = json!({
        "shelf": to_json(shelf)?,
        "selected": shelf.files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
        "changelists": view.changelists.iter().map(|l| l.name.clone()).collect::<Vec<_>>(),
        "changelist": "",
    });
    let app_handle = app.clone();
    let shelf_id = id.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let id = shelf_id.clone();
        async move {
            let paths = non_empty_list(&payload, "paths");
            let remove_applied = payload
                .get("removeApplied")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let state = app.state::<AppState>();
            state
                .commit
                .lock()
                .await
                .unshelve(&id, paths.as_deref(), remove_applied)
                .await?;
            Ok(Value::Null)
        }
    });
    show_dialog(app, &state.dialogs, "commit.unshelve", props, Some(methods)).await?;
    Ok(Value::Null)
}

async fn clean_shelves(app: &AppHandle, state: &AppState) -> Result<Value, RpcError> {
    let props = confirm_props(
        "Clean Shelf",
        "Permanently delete the shelved changes in Recently Deleted?",
        &[("Clean", true), ("Cancel", false)],
        None,
    );
    let Some(choice) = show_dialog(app, &state.dialogs, "confirm", props, None).await? else {
        return Ok(Value::Null);
    };
    if dialog::chosen_button(&choice).as_deref() == Some("Clean") {
        state.commit.lock().await.clean_shelves()?;
    }
    Ok(Value::Null)
}

async fn rename_shelf(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
) -> Result<Value, RpcError> {
    let id = require_id(params, "commit.renameShelf")?;
    // Either the new name is supplied, or the text dialog collects it.
    let name = match str_field(params, "name") {
        Some(name) => Some(name),
        None => {
            let view = state.commit.lock().await.build_state().await?;
            let current = view
                .shelves
                .iter()
                .find(|s| s.id == id)
                .map(|s| s.name.clone())
                .ok_or_else(|| not_found(format!("shelf not found: {id}")))?;
            dialog::input_message(app, state, "Rename Shelved Changelist", &current, "Rename")
                .await?
        }
    };
    let Some(name) = name else {
        return Ok(Value::Null);
    };
    let name = name.trim();
    if name.is_empty() {
        return Err(invalid("the shelf name cannot be empty"));
    }
    state.commit.lock().await.rename_shelf(&id, name)?;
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
    let props = create_patch_props(&view, &keys);
    let app_handle = app.clone();
    let fallback = keys.clone();
    let methods: DialogMethods = Arc::new(move |_dialog_id, method, payload| {
        let app = app_handle.clone();
        let fallback = fallback.clone();
        Box::pin(async move {
            match method.as_str() {
                "browseFile" => Ok(DialogStep::Reply(browse_file(&app, &payload).await?)),
                "browseDir" => Ok(DialogStep::Reply(browse_dir(&app).await?)),
                "submit" => {
                    let keys = non_empty_list(&payload, "keys").unwrap_or(fallback);
                    let to_clipboard = payload
                        .get("toClipboard")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let path = str_field(&payload, "path");
                    let base_path = str_field(&payload, "basePath").map(PathBuf::from);
                    let reverse = bool_field(&payload, "reverse");
                    let patch = app
                        .state::<AppState>()
                        .commit
                        .lock()
                        .await
                        .create_patch(&keys, reverse, base_path.as_deref())
                        .await?;
                    if to_clipboard || path.is_none() {
                        write_clipboard(&app, &patch)?;
                    } else if let Some(path) = path {
                        if is_git_metadata_path(&path) {
                            return Err(invalid(format!(
                                "refusing to write a patch into the git metadata directory: {path}"
                            )));
                        }
                        std::fs::write(&path, patch.as_bytes())
                            .map_err(|e| invalid(format!("cannot write {path}: {e}")))?;
                    }
                    Ok(DialogStep::Resolve(Value::Null))
                }
                _ => Ok(DialogStep::KeepOpen),
            }
        })
    });
    show_dialog(app, &state.dialogs, "commit.createPatch", props, Some(methods)).await?;
    Ok(Value::Null)
}

async fn import_patches(app: &AppHandle, state: &AppState) -> Result<Value, RpcError> {
    let dialog_app = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        dialog_app.dialog().file().blocking_pick_files()
    })
    .await
    .map_err(|e| RpcError::new("unknown", format!("file picker task failed: {e}")))?;
    let Some(files) = picked else {
        return Ok(Value::Null);
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    for file in files {
        if let Ok(path) = file.into_path() {
            paths.push(path);
        }
    }
    if paths.is_empty() {
        return Ok(Value::Null);
    }
    let root = crate::handlers::require_root(state, None)?;
    state
        .commit
        .lock()
        .await
        .import_patches(&root, &paths, None)
        .await?;
    Ok(Value::Null)
}

// ---------------------------------------------------------------- stash

async fn stash_changes(app: &AppHandle, state: &AppState) -> Result<Value, RpcError> {
    let repos: Vec<Value> = state
        .repos
        .repo_summaries()
        .iter()
        .map(|s| json!({ "root": s.root, "name": s.name, "branch": s.active_branch }))
        .collect();
    let default_root = crate::handlers::require_root(state, None)?;
    let props = json!({ "repos": repos, "root": default_root });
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

/// `drop`: drops one stash and returns the refreshed stash list.
pub async fn stash_drop_and_list(
    state: &AppState,
    root: &str,
    ref_name: &str,
) -> Result<Value, RpcError> {
    state.commit.lock().await.stash_drop(root, ref_name).await?;
    stash_list(state, root).await
}

/// `clear`: drops every stash of the repository (`[]` comes back).
pub async fn stash_clear_all(state: &AppState, root: &str) -> Result<Value, RpcError> {
    state.commit.lock().await.stash_clear(root).await?;
    Ok(json!([]))
}

/// `view`: the stash's files, plus a diff window of the first one.
pub async fn stash_view(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    hash: &str,
) -> Result<Value, RpcError> {
    let files = state.commit.lock().await.stash_files(root, hash).await?;
    if let Some(request) = stash_view_request(root, &files) {
        windows::open_diff_window(app, &request)?;
    }
    to_json(&files)
}

/// Diff request of the first file of a stash (`view`).
pub fn stash_view_request(root: &str, files: &[StashFile]) -> Option<DiffWindowRequest> {
    let file = files.first()?;
    let (before, after) = stash_diff_revisions(file, None);
    let mut request = DiffWindowRequest::diff(root, &file.path, &before, &after);
    request.old_path = file.old_path.clone();
    Some(request)
}

async fn unstash_as(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let root = str_field(params, "root")
        .ok_or_else(|| invalid("commit.unstashAs requires a root"))?;
    let ref_name = str_field(params, "ref")
        .ok_or_else(|| invalid("commit.unstashAs requires a ref"))?;
    let view = state.commit.lock().await.build_state().await?;
    let repos: Vec<Value> = view
        .repos
        .iter()
        .map(|r| json!({ "root": r.root, "name": r.name, "branch": r.branch }))
        .collect();
    let props = json!({
        "repos": repos,
        "root": root,
        "ref": ref_name,
        "stashes": stash_list(state, &root).await?,
    });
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
                    let ref_name = str_field(&payload, "ref")
                        .ok_or_else(|| invalid("drop requires a stash"))?;
                    Ok(DialogStep::Reply(
                        stash_drop_and_list(&state, &root, &ref_name).await?,
                    ))
                }
                "clear" => {
                    let root = str_field(&payload, "root")
                        .ok_or_else(|| invalid("clear requires a repository"))?;
                    let root = require_open_repo(&state, &root)?;
                    Ok(DialogStep::Reply(stash_clear_all(&state, &root).await?))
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
                    let root = str_field(&payload, "root")
                        .ok_or_else(|| invalid("commit.unstash requires a repository"))?;
                    let root = require_open_repo(&state, &root)?;
                    let ref_name = str_field(&payload, "ref")
                        .ok_or_else(|| invalid("commit.unstash requires a stash"))?;
                    let branch = str_field(&payload, "branch");
                    let commit = state.commit.lock().await;
                    if let Some(branch) = branch {
                        commit.stash_branch(&root, &branch, &ref_name).await?;
                    } else {
                        commit
                            .stash_apply(
                                &root,
                                &ref_name,
                                bool_field(&payload, "pop"),
                                bool_field(&payload, "reinstateIndex"),
                            )
                            .await?;
                    }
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
pub fn stash_diff_revisions(file: &StashFile, with_local: Option<&str>) -> (String, String) {
    let revision = |rev: &str| {
        if rev.is_empty() {
            "HEAD".to_string()
        } else {
            rev.to_string()
        }
    };
    match with_local {
        Some("before") => (revision(&file.left), "WORKTREE".to_string()),
        Some("after") => (revision(&file.right), "WORKTREE".to_string()),
        _ => (
            revision(&file.left),
            if file.right.is_empty() {
                "WORKTREE".to_string()
            } else {
                file.right.clone()
            },
        ),
    }
}

async fn stash_diff(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let file: StashFile = serde_json::from_value(
        params
            .get("file")
            .cloned()
            .ok_or_else(|| invalid("commit.stashDiff requires a file"))?,
    )
    .map_err(|e| invalid(format!("invalid stash file: {e}")))?;
    let root = require_open_repo(state, &file.root)?;
    validate_repo_relative_path(&root, &file.path)?;
    let with_local = str_field(params, "withLocal");
    let (before, after) = stash_diff_revisions(&file, with_local.as_deref());
    let mut request = DiffWindowRequest::diff(&root, &file.path, &before, &after);
    request.old_path = file.old_path.clone();
    windows::open_diff_window(app, &request)?;
    Ok(Value::Null)
}

// ---------------------------------------------------------------- shelf diffs

async fn shelf_diff(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
    with_local: bool,
) -> Result<Value, RpcError> {
    let id = require_id(params, "commit.shelfDiff")?;
    let path = str_field(params, "path")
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
    let before = file
        .old_blob
        .clone()
        .ok_or_else(|| invalid("this shelved file has no previous revision (added file)"))?;
    let after = if with_local {
        "WORKTREE".to_string()
    } else {
        file.new_blob
            .clone()
            .ok_or_else(|| invalid("this shelved file has no stored revision"))?
    };
    let mut request = DiffWindowRequest::diff(&shelf.root, &path, &before, &after);
    request.old_path = file.old_path.clone();
    windows::open_diff_window(app, &request)?;
    Ok(Value::Null)
}

async fn shelf_patch(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
    to_clipboard: bool,
) -> Result<Value, RpcError> {
    let id = require_id(params, "commit.shelfCreatePatch")?;
    let paths = non_empty_list(params, "paths");
    let patch = {
        let commit = state.commit.lock().await;
        commit.shelf_patch_text(&id, paths.as_deref())
    };
    if to_clipboard {
        write_clipboard(app, &patch)?;
        return Ok(Value::Null);
    }
    let dialog_app = app.clone();
    let saved = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        dialog_app
            .dialog()
            .file()
            .set_file_name("changes.patch")
            .blocking_save_file()
    })
    .await
    .map_err(|e| RpcError::new("unknown", format!("save dialog task failed: {e}")))?;
    let Some(file) = saved else {
        return Ok(Value::Null);
    };
    let path = file
        .into_path()
        .map_err(|e| invalid(format!("chosen path is not accessible: {e}")))?;
    std::fs::write(&path, patch.as_bytes())
        .map_err(|e| invalid(format!("cannot write {}: {e}", path.display())))?;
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
        let (root, path) = split_change_key(key)
            .ok_or_else(|| invalid(format!("invalid change key: {key}")))?;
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
        let (root, path) = split_change_key(&key)
            .ok_or_else(|| invalid(format!("invalid change key: {key}")))?;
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

async fn copy_path(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let keys = str_list_field(params, "keys");
    let kind = str_field(params, "kind").unwrap_or_else(|| "absolute".to_string());
    let view = state.commit.lock().await.build_state().await?;
    let changes = changes_for_keys(&view, &keys);
    let mut lines: Vec<String> = Vec::new();
    for change in &changes {
        let line = match kind.as_str() {
            "name" => change.path.rsplit('/').next().unwrap_or(&change.path).to_string(),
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
    write_clipboard(app, &lines.join("\n"))?;
    Ok(Value::Null)
}

async fn merge_conflict(
    app: &AppHandle,
    state: &AppState,
    params: &Value,
) -> Result<Value, RpcError> {
    let key = str_field(params, "key")
        .ok_or_else(|| invalid("commit.mergeConflict requires a change key"))?;
    let (root, path) = split_change_key(&key)
        .ok_or_else(|| invalid(format!("invalid change key: {key}")))?;
    let (root, repo) = crate::handlers::require_repo(state, Some(root))?;
    crate::handlers::validate_repo_relative_path(&root, &path)?;
    let snapshot = state.conflicts.start_session(&repo, None).await?;
    // Opened straight from the context menu: the window finishes its own
    // single-file session (no Conflicts dialog is behind it).
    windows::open_merge_window(
        app,
        state,
        &snapshot.session_id,
        &root,
        &path,
        None,
        true,
    )?;
    Ok(json!({ "sessionId": snapshot.session_id }))
}

async fn operation(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let action = str_field(params, "action")
        .ok_or_else(|| invalid("commit.operation requires an action"))?;
    let root = crate::handlers::require_root(state, str_field(params, "root"))?;
    let root_path = Path::new(&root);
    let outcome = match action.as_str() {
        "abort" => {
            engine::abort_operation(&state.executor, root_path).await?;
            return Ok(Value::Null);
        }
        "continue" => engine::continue_operation(&state.executor, root_path).await?,
        "skip" => engine::skip_commit(&state.executor, root_path).await?,
        other => return Err(invalid(format!("unknown operation action {other:?}"))),
    };
    dialog::open_conflicts_if_any(app, state, &root).await?;
    Ok(outcome_json(&outcome))
}

// ---------------------------------------------------------------- helpers

/// Whether every selected shelf is already in "Recently Deleted": deleting
/// it then removes it for good instead of moving it again.
pub fn shelves_in_recycle_bin(shelves: &[ShelfInfo], ids: &[String]) -> bool {
    !ids.is_empty()
        && ids
            .iter()
            .all(|id| shelves.iter().any(|s| &s.id == id && s.deleted == Some(true)))
}

fn require_id(params: &Value, context: &str) -> Result<String, RpcError> {
    str_field(params, "id").ok_or_else(|| invalid(format!("{context} requires an id")))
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
    Path::new(path).components().any(|component| match component {
        Component::Normal(segment) => segment.eq_ignore_ascii_case(".git"),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_state;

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
        crate::handlers::app::open_repo(&state, &root).await.unwrap();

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
        assert_eq!(require_id(&json!({ "id": "shelf-1" }), "x").unwrap(), "shelf-1");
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
    #[test]
    fn edit_changelist_excludes_its_own_name() {
        let (mut view, _) = view_with_change();
        view.changelists.push(
            serde_json::from_value(json!({
                "id": "cl-feature",
                "name": "Feature",
                "isDefault": false,
                "files": [],
                "changes": [],
            }))
            .unwrap(),
        );
        let props = edit_changelist_props(&view, "cl-feature").unwrap();
        assert_eq!(props["mode"], "edit");
        assert_eq!(props["name"], "Feature");
        // The other list is offered for validation, the edited one is not.
        assert_eq!(props["existing"], json!(["Default"]));
        assert!(!props["existing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "Feature"));
        assert!(edit_changelist_props(&view, "cl-missing").is_err());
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
            stash_diff_revisions(&file, Some("before")),
            ("LEFT".to_string(), "WORKTREE".to_string())
        );
        assert_eq!(
            stash_diff_revisions(&file, Some("after")),
            ("RIGHT".to_string(), "WORKTREE".to_string())
        );
        assert_eq!(
            stash_diff_revisions(&file, None),
            ("LEFT".to_string(), "RIGHT".to_string())
        );
        // Empty sides fall back to the working tree / HEAD.
        let empty = stash_file("", "");
        assert_eq!(
            stash_diff_revisions(&empty, None),
            ("HEAD".to_string(), "WORKTREE".to_string())
        );
        assert_eq!(
            stash_diff_revisions(&empty, Some("before")),
            ("HEAD".to_string(), "WORKTREE".to_string())
        );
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
        crate::handlers::app::open_repo(&state, &root).await.unwrap();

        let list = stash_list(&state, &root).await.unwrap();
        let stashes = list.as_array().unwrap();
        assert_eq!(stashes.len(), 1);
        let ref_name = stashes[0]["ref"].as_str().unwrap().to_string();
        let hash = stashes[0]["hash"].as_str().unwrap().to_string();
        assert_eq!(stashes[0]["message"], "wip");

        // `view` loads the files of the stash (no window in a headless test).
        let files = state.commit.lock().await.stash_files(&root, &hash).await.unwrap();
        assert!(files.iter().any(|f| f.path == "a.txt"));
        let request = stash_view_request(&root, &files).expect("diff request");
        assert_eq!(request.path, "a.txt");

        let after_drop = stash_drop_and_list(&state, &root, &ref_name).await.unwrap();
        assert!(after_drop.as_array().unwrap().is_empty());
        // A second stash can be cleared in bulk.
        crate::handlers::test_support::write(&dir, "a.txt", "again\n");
        crate::handlers::test_support::git(&dir, &["stash", "push", "-q", "-m", "again"]);
        assert_eq!(stash_list(&state, &root).await.unwrap().as_array().unwrap().len(), 1);
        assert_eq!(stash_clear_all(&state, &root).await.unwrap(), json!([]));
        assert!(stash_list(&state, &root).await.unwrap().as_array().unwrap().is_empty());
    }
}
