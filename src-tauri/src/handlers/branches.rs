//! `branches` namespace: the Branches popup state, its settings, ref action
//! menus and the ref actions (p2-commit-web-summary.md §2.2).
//!
//! Event: `branches` / `state` (the full `BranchesState`) after every
//! change, plus `branches` / `fetching` while a fetch is running.

use rebased_core::ops::branches;
use rebased_core::ops::engine::{self};
use rebased_core::ops::remote::{self, FetchRemote};
use rebased_core::ops::update;
use rebased_types::branches::{BranchesSettings, BranchRefKind, RefAddress};
use serde_json::{json, Value};
use std::sync::Arc;

use tauri::{AppHandle, Manager};

use crate::dialog_host::{show_dialog, DialogMethods, DialogStep};
use crate::errors::{bool_field, invalid, str_field, to_json, unknown_method};
use crate::events;
use crate::handlers::dialog;
use crate::handlers::log;
use crate::rpc::RpcError;
use crate::windows::MAIN_WINDOW;
use crate::AppState;

/// KV key of the persisted Branches settings.
const SETTINGS_KEY: &str = "branches.settings";

/// Dispatches `branches.*`.
pub async fn dispatch(
    app: &AppHandle,
    state: &AppState,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    let params = params.unwrap_or(Value::Null);
    match method {
        "ready" => to_json(&build_state(state).await?),
        "fetch" => fetch(app, state).await,
        "setSetting" => {
            let key = str_field(&params, "key")
                .ok_or_else(|| invalid("branches.setSetting requires a key"))?;
            let value = bool_field(&params, "value");
            let mut settings = load_settings(state);
            apply_setting(&mut settings, &key, value)?;
            save_settings(state, &settings)?;
            emit_state(app, state).await?;
            Ok(Value::Null)
        }
        "toggleFavorite" => {
            let address = parse_address(&params)?;
            let root = match &address.root {
                Some(root) => root.clone(),
                None => crate::handlers::require_root(state, None)?,
            };
            let full_name = full_ref_name(&address);
            state.repos.toggle_favorite(&root, &full_name).await?;
            emit_state(app, state).await?;
            Ok(Value::Null)
        }
        "runTop" => run_top(app, state, &params).await,
        "refActions" => {
            let address = parse_address(&params)?;
            let root = match &address.root {
                Some(root) => root.clone(),
                None => crate::handlers::require_root(state, None)?,
            };
            let settings = load_settings(state);
            let actions = branches::ref_actions(
                &state.executor,
                std::path::Path::new(&root),
                &address.name,
                address.ref_type,
                settings.sync_control,
                mac(),
            )
            .await?;
            to_json(&actions)
        }
        "runRef" => run_ref(app, state, &params).await,
        other => Err(unknown_method("branches", other)),
    }
}

fn mac() -> bool {
    cfg!(target_os = "macos")
}

/// The full `BranchesState` (ready / state events).
pub async fn build_state(state: &AppState) -> Result<rebased_types::BranchesState, RpcError> {
    let settings = load_settings(state);
    let repos = state.repos.repositories();
    branches::branches_state(
        &state.executor,
        &repos,
        settings,
        Some(&state.store),
        mac(),
    )
    .await
    .map_err(Into::into)
}

async fn emit_state(app: &AppHandle, state: &AppState) -> Result<(), RpcError> {
    let value = to_json(&build_state(state).await?)?;
    events::emit_event(app, "branches", "state", value);
    Ok(())
}

fn default_settings() -> BranchesSettings {
    BranchesSettings {
        group_by_directory: false,
        group_by_repository: true,
        show_recent: true,
        show_tags: true,
        search_actions: true,
        sync_control: true,
    }
}

/// The persisted settings (`branches.settings`), defaults when absent.
pub fn load_settings(state: &AppState) -> BranchesSettings {
    state
        .store
        .get_kv(SETTINGS_KEY)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_else(default_settings)
}

fn save_settings(state: &AppState, settings: &BranchesSettings) -> Result<(), RpcError> {
    let value = to_json(settings)?;
    state.store.set_kv(SETTINGS_KEY, value)?;
    Ok(())
}

/// Applies one `branches.setSetting` key.
pub fn apply_setting(
    settings: &mut BranchesSettings,
    key: &str,
    value: bool,
) -> Result<(), RpcError> {
    match key {
        "searchActions" => settings.search_actions = value,
        "groupByDirectory" => settings.group_by_directory = value,
        "groupByRepository" => settings.group_by_repository = value,
        "syncControl" => settings.sync_control = value,
        "showRecent" => settings.show_recent = value,
        "showTags" => settings.show_tags = value,
        other => return Err(invalid(format!("unknown branches setting {other:?}"))),
    }
    Ok(())
}

fn parse_address(params: &Value) -> Result<RefAddress, RpcError> {
    if str_field(params, "name").is_none() {
        return Err(invalid("a ref name is required"));
    }
    serde_json::from_value(params.clone())
        .map_err(|e| invalid(format!("invalid ref address: {e}")))
}

fn full_ref_name(address: &RefAddress) -> String {
    full_ref_name_of(&address.name, address.ref_type)
}

/// Full git ref name of a ref: a tag is `refs/tags/…`, a remote branch is
/// `refs/remotes/…` (never `refs/heads/…`), a local branch is `refs/heads/…`.
pub(crate) fn full_ref_name_of(name: &str, kind: BranchRefKind) -> String {
    match kind {
        BranchRefKind::Tag => format!("refs/tags/{name}"),
        BranchRefKind::Remote => format!("refs/remotes/{name}"),
        BranchRefKind::Local => format!("refs/heads/{name}"),
    }
}

// ---------------------------------------------------------------- actions

async fn fetch(app: &AppHandle, state: &AppState) -> Result<Value, RpcError> {
    events::emit_event(app, "branches", "fetching", json!({ "fetching": true }));
    let mut failures: Vec<String> = Vec::new();
    for repo in state.repos.repositories() {
        let result = remote::fetch(
            &state.executor,
            repo.root(),
            &FetchRemote::All,
            false,
            &rebased_core::ops::engine::RunOptions::default(),
        )
        .await;
        match result {
            Ok(r) if !r.ok => failures.push(format!(
                "{}: {}",
                repo.name(),
                r.error.map(|e| e.message).unwrap_or_default()
            )),
            Ok(_) => {
                let _ = repo.refresh().await;
            }
            Err(e) => failures.push(format!("{}: {e}", repo.name())),
        }
    }
    events::emit_event(app, "branches", "fetching", json!({ "fetching": false }));
    let _ = emit_state(app, state).await;
    Ok(json!({ "failures": failures }))
}

async fn run_top(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let action = str_field(params, "action")
        .ok_or_else(|| invalid("branches.runTop requires an action"))?;
    // The shell passes the repository of the popup; the active repository is
    // only the fallback (multi-repository workbenches).
    let root = crate::handlers::require_root(state, str_field(params, "root"))?;
    let root = crate::handlers::require_open_repo(state, &root)?;
    let action_id = action.rsplit('.').next().unwrap_or(action.as_str());
    if action.starts_with("ideagittool.branch.") || action.starts_with("ideagittool.tag.") {
        // runTop only carries the global commands; ref actions go to runRef.
        return Err(invalid(format!("{action} is a ref action, use runRef")));
    }
    // Worktree commands keep their `worktree.` namespace; a bare `open` /
    // `create` (prefix stripped by a caller) is routed the same way.
    match worktree_command(&action) {
        Some(true) => return open_worktree_path(state, &root, params).await,
        Some(false) => {
            let from = str_field(params, "branch")
                .or_else(|| str_field(params, "name"))
                .or_else(|| str_field(params, "ref"));
            open_new_worktree_dialog(app, state, &root, from.as_deref().unwrap_or("")).await?;
            let _ = emit_state(app, state).await;
            return Ok(Value::Null);
        }
        None => {}
    }
    match action_id {
        "updateProject" => {
            let results = update::update_project(
                &state.executor,
                &[std::path::PathBuf::from(&root)],
                update::UpdateMethodChoice::BranchDefault,
                update::CleanWorkingTreePolicy::AutoStash,
                None,
            )
            .await?;
            for result in &results {
                dialog::open_conflicts_if_any(app, state, &result.root).await?;
            }
            let _ = emit_state(app, state).await;
            Ok(json!({ "updated": results.len() }))
        }
        "abortOperation" => {
            engine::abort_operation(&state.executor, std::path::Path::new(&root)).await?;
            let _ = emit_state(app, state).await;
            Ok(Value::Null)
        }
        "continueOperation" => {
            let outcome =
                engine::continue_operation(&state.executor, std::path::Path::new(&root)).await?;
            dialog::open_conflicts_if_any(app, state, &root).await?;
            let _ = emit_state(app, state).await;
            Ok(crate::handlers::ops::outcome_json(&outcome))
        }
        "skipCommit" => {
            let outcome =
                engine::skip_commit(&state.executor, std::path::Path::new(&root)).await?;
            dialog::open_conflicts_if_any(app, state, &root).await?;
            let _ = emit_state(app, state).await;
            Ok(crate::handlers::ops::outcome_json(&outcome))
        }
        // The Commit panel is shell UI: re-dispatch its shortcut so the menu
        // accelerator and the shell's key handler share one implementation.
        "commit" => {
            if let Some(main) = app.get_webview_window(MAIN_WINDOW) {
                let _ = main.eval(
                    "window.dispatchEvent(new KeyboardEvent('keydown',{key:'k',metaKey:true,bubbles:true}))",
                );
            }
            Ok(Value::Null)
        }
        // No Push dialog is driven by the host yet: the Branches "Push…"
        // action pushes the current branch to the default remote directly.
        "push" => {
            let repo = state
                .repos
                .get(&root)
                .ok_or_else(|| crate::errors::not_found(format!("repository is not open: {root}")))?;
            let branch = repo
                .info()
                .branch
                .ok_or_else(|| invalid("push is not possible in the detached HEAD state"))?;
            let remotes = remote::list_remotes(&state.executor, std::path::Path::new(&root)).await?;
            let remote_name = remote::default_remote(&remotes)
                .ok_or_else(|| invalid("the repository has no remote"))?;
            let spec = remote::PushSpec {
                remote: remote_name,
                source: branch.clone(),
                target: branch,
                set_upstream: true,
                ..Default::default()
            };
            let outcome = remote::push(
                &state.executor,
                std::path::Path::new(&root),
                &spec,
                &rebased_core::ops::engine::RunOptions::default(),
            )
            .await?;
            let _ = repo.refresh().await;
            let _ = emit_state(app, state).await;
            Ok(json!({ "ok": outcome.is_ok(), "output": outcome.output }))
        }
        "createBranch" => {
            open_new_branch_dialog(app, state, &root, "", None).await?;
            Ok(Value::Null)
        }
        other @ "checkoutTagOrRevision" => Err(crate::errors::unsupported(format!(
            "branches.runTop {other}: the dialog flow is not wired yet"
        ))),
        other => Err(invalid(format!("unknown top action {other:?}"))),
    }
}

/// `ops.newBranch` dialog → `git branch` / `git checkout -b` (shared by the
/// Branches popup and the log context menu).
pub async fn open_new_branch_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    initial: &str,
    from: Option<String>,
) -> Result<Option<String>, RpcError> {
    let repo = state
        .repos
        .get(root)
        .ok_or_else(|| crate::errors::not_found(format!("repository is not open: {root}")))?;
    let (locals, remotes): (Vec<String>, Vec<String>) = repo
        .refs()
        .iter()
        .filter(|r| {
            r.ref_type == rebased_types::RefType::Local
                || r.ref_type == rebased_types::RefType::Remote
        })
        .fold((Vec::new(), Vec::new()), |(mut l, mut r), reference| {
            if reference.ref_type == rebased_types::RefType::Local {
                l.push(reference.name.clone());
            } else {
                r.push(reference.name.clone());
            }
            (l, r)
        });
    let current_branch = repo.info().branch.unwrap_or_default();
    let props = json!({
        "title": format!("New Branch from '{}'", from.as_deref().unwrap_or(&current_branch)),
        "okLabel": "Create",
        "initial": initial,
        "mode": "create",
        "checkout": true,
        "showCheckout": true,
        "showOverwrite": true,
        "locals": locals,
        "remotes": remotes,
        "renaming": Value::Null,
    });
    let app_handle = app.clone();
    let root_owned = root.to_string();
    let methods: DialogMethods = Arc::new(move |_id, method, payload| {
        let app = app_handle.clone();
        let root = root_owned.clone();
        let from = from.clone();
        Box::pin(async move {
            if method != "submit" {
                return Ok(DialogStep::KeepOpen);
            }
            let name = str_field(&payload, "name")
                .ok_or_else(|| invalid("Specify name for the new branch"))?;
            let checkout = payload
                .get("checkout")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let overwrite = bool_field(&payload, "overwrite");
            let state = app.state::<AppState>();
            let options = branches::CreateBranchOptions {
                name: &name,
                from: from.as_deref(),
                checkout,
                overwrite,
                track: false,
                smart_policy: rebased_core::ops::engine::SmartPolicy::Smart,
            };
            branches::create_branch(
                &state.executor,
                std::path::Path::new(&root),
                &options,
                Some(&state.store),
            )
            .await?;
            if let Some(repo) = state.repos.get(&root) {
                let _ = repo.refresh().await;
            }
            Ok(DialogStep::Resolve(json!({ "name": name })))
        })
    });
    let outcome = show_dialog(
        app,
        &state.dialogs,
        "ops.newBranch",
        props,
        Some(methods),
    )
    .await?;
    Ok(outcome.and_then(|v| str_field(&v, "name")))
}

/// Opens the Tag creation dialog (`ops.tag`) targeting `commit` (or `HEAD` when `None`).
pub async fn open_new_tag_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    commit: Option<String>,
) -> Result<Option<String>, RpcError> {
    let repo = state
        .repos
        .get(root)
        .ok_or_else(|| crate::errors::not_found(format!("repository is not open: {root}")))?;
    let info = repo.info();
    let tags: Vec<String> = repo
        .refs()
        .iter()
        .filter(|r| r.ref_type == rebased_types::RefType::Tag)
        .map(|r| r.name.clone())
        .collect();
    let props = json!({
        "root": root,
        "repoName": info.name,
        "currentBranch": info.branch.unwrap_or_default(),
        "commit": commit,
        "tags": tags,
    });
    let app_handle = app.clone();
    let root_owned = root.to_string();
    let methods: DialogMethods = Arc::new(move |_id, method, payload| {
        let app = app_handle.clone();
        let root = root_owned.clone();
        Box::pin(async move {
            if method != "submit" {
                return Ok(DialogStep::KeepOpen);
            }
            let name = str_field(&payload, "name")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("Specify tag name"))?;
            let force = bool_field(&payload, "force");
            let commit_target = str_field(&payload, "commit")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let message = str_field(&payload, "message")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let state = app.state::<AppState>();
            rebased_core::ops::history::create_tag(
                &state.executor,
                std::path::Path::new(&root),
                &name,
                message.as_deref(),
                commit_target.as_deref(),
                force,
            )
            .await?;
            if let Some(repo) = state.repos.get(&root) {
                let _ = repo.refresh().await;
            }
            Ok(DialogStep::Resolve(json!({ "name": name })))
        })
    });
    let outcome = show_dialog(app, &state.dialogs, "ops.tag", props, Some(methods)).await?;
    Ok(outcome.and_then(|v| str_field(&v, "name")))
}

// ---------------------------------------------------------------- worktrees

/// Worktree commands of `runTop` / `runRef` (`Some(true)` = open,
/// `Some(false)` = create). The `worktree.` prefix is never dropped blindly:
/// bare `open` / `create` are still routed explicitly so no other command is
/// swallowed.
pub(crate) fn worktree_command(action: &str) -> Option<bool> {
    match action {
        "worktree.open" | "open" | "openWorktree" => Some(true),
        "worktree.create" | "create" | "newWorktree" => Some(false),
        _ => None,
    }
}

/// `worktree.open`: opens a directory reported by `git worktree list` (a
/// branch checked out elsewhere), never an arbitrary path.
pub async fn open_worktree_path(
    state: &AppState,
    root: &str,
    params: &Value,
) -> Result<Value, RpcError> {
    let requested = str_field(params, "path");
    let branch = str_field(params, "branch").or_else(|| str_field(params, "name"));
    let worktrees =
        rebased_core::ops::worktrees::list_worktrees(&state.executor, std::path::Path::new(root))
            .await;
    let found = match (&requested, &branch) {
        (Some(path), _) => worktrees
            .iter()
            .find(|w| rebased_core::ops::worktrees::same_path(&w.path, path)),
        (None, Some(branch)) => worktrees
            .iter()
            .find(|w| w.branch.as_deref() == Some(branch.as_str())),
        (None, None) => None,
    }
    .ok_or_else(|| {
        crate::errors::not_found(match (&requested, &branch) {
            (Some(path), _) => format!("no worktree at {path}"),
            (None, Some(branch)) => {
                format!("branch {branch} is not checked out in another worktree")
            }
            (None, None) => "worktree.open requires a path or a branch".to_string(),
        })
    })?;
    crate::handlers::open_trusted_path(&found.path)?;
    Ok(Value::Null)
}

/// Native folder picker of the New Worktree dialog (`browse`).
async fn pick_folder(app: &AppHandle, current: Option<String>) -> Result<Value, RpcError> {
    let dialog_app = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        let dialog = dialog_app.dialog().file();
        let dialog = match current {
            Some(directory) => dialog.set_directory(directory),
            None => dialog,
        };
        dialog.blocking_pick_folder()
    })
    .await
    .map_err(|e| RpcError::new("unknown", format!("folder picker task failed: {e}")))?;
    let Some(folder) = picked else {
        return Ok(Value::Null);
    };
    let path = folder
        .into_path()
        .map_err(|e| invalid(format!("chosen folder is not accessible: {e}")))?;
    Ok(Value::String(path.to_string_lossy().into_owned()))
}

/// Failure message of a non-successful worktree creation.
fn outcome_error(outcome: &engine::OperationOutcome) -> RpcError {
    let value = crate::handlers::ops::outcome_json(outcome);
    let message = value["message"]
        .as_str()
        .or_else(|| value["output"].as_str())
        .unwrap_or("the worktree could not be created")
        .to_string();
    invalid(message)
}

/// `ops.newWorktree` dialog (`web/src/dialog/dialogs/ops/worktree.tsx`):
/// source branch, optional new branch, project name and location.
pub async fn open_new_worktree_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    from: &str,
) -> Result<Option<String>, RpcError> {
    let repo = state
        .repos
        .get(root)
        .ok_or_else(|| crate::errors::not_found(format!("repository is not open: {root}")))?;
    let info = repo.info();
    let (refs, tags): (Vec<Value>, Vec<String>) =
        repo.refs()
            .iter()
            .fold((Vec::new(), Vec::new()), |(mut refs, mut tags), r| {
                match r.ref_type {
                    rebased_types::RefType::Local => {
                        refs.push(json!({ "name": r.name, "type": "local" }))
                    }
                    rebased_types::RefType::Remote => {
                        refs.push(json!({ "name": r.name, "type": "remote" }))
                    }
                    rebased_types::RefType::Tag => tags.push(r.name.clone()),
                    _ => {}
                }
                (refs, tags)
            });
    let parent = std::path::Path::new(root)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let props = json!({
        "repos": [{
            "root": root,
            "name": repo.name(),
            "current": info.branch,
            "refs": refs,
            "tags": tags,
        }],
        "root": root,
        "ref": from,
        "parent": parent,
    });
    let app_handle = app.clone();
    let root_owned = root.to_string();
    let methods: DialogMethods = Arc::new(move |_id, method, payload| {
        let app = app_handle.clone();
        let root = root_owned.clone();
        Box::pin(async move {
            match method.as_str() {
                "browse" => {
                    let current = str_field(&payload, "current");
                    Ok(DialogStep::Reply(pick_folder(&app, current).await?))
                }
                "submit" => {
                    let state = app.state::<AppState>();
                    let repo_root = str_field(&payload, "root").unwrap_or(root);
                    let repo_root = crate::handlers::require_open_repo(&state, &repo_root)?;
                    let reference = str_field(&payload, "ref")
                        .ok_or_else(|| invalid("Select a branch to check out"))?;
                    let name = str_field(&payload, "name")
                        .ok_or_else(|| invalid("Specify a project name"))?;
                    let parent = match str_field(&payload, "parent") {
                        Some(parent) => parent,
                        None => std::path::Path::new(&repo_root)
                            .parent()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    };
                    if parent.trim().is_empty() {
                        return Err(invalid("Select a location for the worktree"));
                    }
                    let path = std::path::Path::new(&parent).join(&name);
                    let request = rebased_core::ops::worktrees::CreateWorktreeRequest {
                        path: path.to_string_lossy().into_owned(),
                        reference,
                        new_branch: str_field(&payload, "newBranch"),
                        force: false,
                    };
                    let outcome = rebased_core::ops::worktrees::create_worktree(
                        &state.executor,
                        std::path::Path::new(&repo_root),
                        &request,
                        &engine::RunOptions::default(),
                    )
                    .await?;
                    if !matches!(outcome, engine::OperationOutcome::Success { .. }) {
                        return Err(outcome_error(&outcome));
                    }
                    if let Some(repo) = state.repos.get(&repo_root) {
                        let _ = repo.refresh().await;
                    }
                    // "Create & Open Worktree".
                    crate::handlers::open_trusted_path(&request.path)?;
                    Ok(DialogStep::Resolve(json!({ "path": request.path })))
                }
                _ => Ok(DialogStep::KeepOpen),
            }
        })
    });
    let outcome = show_dialog(app, &state.dialogs, "ops.newWorktree", props, Some(methods)).await?;
    Ok(outcome.and_then(|value| str_field(&value, "path")))
}

async fn run_ref(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let address = parse_address(params)?;
    let action = str_field(params, "action")
        .ok_or_else(|| invalid("branches.runRef requires an action"))?;
    let root = match &address.root {
        Some(root) => root.clone(),
        None => crate::handlers::require_root(state, None)?,
    };
    let args = json!({
        "id": action,
        "name": address.name,
        "type": match address.ref_type {
            BranchRefKind::Local => "local",
            BranchRefKind::Remote => "remote",
            BranchRefKind::Tag => "tag",
        },
        "root": root,
        "currentBranch": str_field(params, "currentBranch"),
        "path": str_field(params, "path"),
        "arg": str_field(params, "arg"),
    });
    let value = log::branch_action(app, state, &args).await?;
    let _ = emit_state(app, state).await;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_state;

    #[test]
    fn settings_defaults_match_intellij() {
        let settings = default_settings();
        assert!(settings.sync_control);
        assert!(settings.show_recent);
        assert!(!settings.group_by_directory);
        assert!(settings.group_by_repository);
    }

    #[test]
    fn setting_patch_updates_one_key() {
        let mut settings = default_settings();
        apply_setting(&mut settings, "groupByDirectory", true).unwrap();
        assert!(settings.group_by_directory);
        assert!(settings.group_by_repository);
        assert!(apply_setting(&mut settings, "nope", true).is_err());
    }

    #[test]
    fn ref_addresses_map_onto_full_ref_names() {
        let local = RefAddress {
            root: None,
            name: "main".into(),
            ref_type: BranchRefKind::Local,
        };
        assert_eq!(full_ref_name(&local), "refs/heads/main");
        let remote = RefAddress {
            root: None,
            name: "origin/main".into(),
            ref_type: BranchRefKind::Remote,
        };
        assert_eq!(full_ref_name(&remote), "refs/remotes/origin/main");
        let tag = RefAddress {
            root: None,
            name: "v1.0".into(),
            ref_type: BranchRefKind::Tag,
        };
        assert_eq!(full_ref_name(&tag), "refs/tags/v1.0");
        // The favorite toggle of the log menus uses the same mapping: a
        // remote branch is never pinned as `refs/heads/…`.
        assert_eq!(
            full_ref_name_of("origin/main", BranchRefKind::Remote),
            "refs/remotes/origin/main"
        );
        assert_eq!(
            full_ref_name_of("v1.0", BranchRefKind::Tag),
            "refs/tags/v1.0"
        );
        assert_eq!(
            full_ref_name_of("feature", BranchRefKind::Local),
            "refs/heads/feature"
        );
    }

    /// Worktree commands keep their namespace; unrelated branch commands are
    /// not swallowed by a stitched `open` / `create` suffix.
    #[test]
    fn worktree_commands_keep_their_prefix() {
        assert_eq!(worktree_command("worktree.open"), Some(true));
        assert_eq!(worktree_command("open"), Some(true));
        assert_eq!(worktree_command("openWorktree"), Some(true));
        assert_eq!(worktree_command("worktree.create"), Some(false));
        assert_eq!(worktree_command("create"), Some(false));
        assert_eq!(worktree_command("newWorktree"), Some(false));
        for action in [
            "checkout",
            "compare",
            "showDiffWithWorkingTree",
            "ideagittool.branch.checkout",
            "ideagittool.createBranch",
            "reopen",
        ] {
            assert_eq!(worktree_command(action), None, "action {action}");
        }
    }

    #[test]
    fn persisted_settings_round_trip() {
        let state = test_state();
        assert!(load_settings(&state).sync_control);
        let mut settings = default_settings();
        settings.show_tags = false;
        save_settings(&state, &settings).unwrap();
        assert!(!load_settings(&state).show_tags);
    }

    #[test]
    fn address_requires_a_name() {
        assert!(parse_address(&json!({})).is_err());
    }
}
