//! `branches` namespace: the Branches popup state, its settings, ref action
//! menus and the ref actions (p2-commit-web-summary.md §2.2).
//!
//! Event: `branches` / `state` (the full `BranchesState`) after every
//! change, plus `branches` / `fetching` while a fetch is running.

use rebased_core::ops::branches;
use rebased_core::ops::engine::{self};
use rebased_core::ops::remote::{self, FetchRemote};
use rebased_types::branches::{BranchRefKind, BranchesSettings, RefAddress};
use serde_json::{json, Value};
use std::sync::Arc;

use tauri::{AppHandle, Manager};

use crate::dialog_host::{show_dialog, DialogMethods, DialogStep};
use crate::errors::{bool_field, invalid, str_field, to_json, unknown_method};
use crate::handlers::app::{typed_params, typed_result};
use crate::handlers::dialog;
use crate::handlers::log;
use crate::rpc::RpcError;
use crate::windows::MAIN_WINDOW;
use crate::AppState;

mod scoped_fetch;
pub(super) use scoped_fetch::fetch_selected;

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
            favorite(state, &params, None).await?;
            emit_state(app, state).await?;
            Ok(Value::Null)
        }
        "runTop" => run_top(app, state, &params).await,
        "refActions" => {
            let address = parse_address(&params)?;
            let root = address
                .root
                .as_deref()
                .ok_or_else(|| invalid("Select a branch in one repository."))?;
            let root = crate::handlers::require_open_repo(state, root)?;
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
    branches::branches_state(&state.executor, &repos, settings, Some(&state.store), mac())
        .await
        .map_err(Into::into)
}

async fn emit_state(app: &AppHandle, state: &AppState) -> Result<(), RpcError> {
    let snapshot = build_state(state).await?;
    let _ = tauri_specta::Event::emit(&BranchesStateEvent { state: snapshot }, app);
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
    serde_json::from_value(params.clone()).map_err(|e| invalid(format!("invalid ref address: {e}")))
}

/// Both the log and popup set an explicit preference per displayed repository.
/// Keep the old toggle command for single-root clients, never infer an active root.
pub(super) async fn favorite(
    state: &AppState,
    params: &Value,
    tab: Option<&str>,
) -> Result<(), RpcError> {
    let invalid_target = || invalid("Select an existing local or remote branch in one repository.");
    let address = parse_address(params)?;
    let root = address.root.as_deref().ok_or_else(invalid_target)?;
    if address.ref_type == BranchRefKind::Tag || !params["roots"].is_null() {
        return Err(invalid_target());
    }
    let desired = match &params["arg"] {
        Value::Null => None,
        Value::String(value) if value == "add" => Some(true),
        Value::String(value) if value == "remove" => Some(false),
        _ => return Err(invalid_target()),
    };
    let _guard = state.commit.lock().await;
    let repo = state.repos.get(root).ok_or_else(invalid_target)?;
    if let Some(id) = tab {
        if !state
            .log
            .tab(id)
            .ok_or_else(invalid_target)?
            .contains_repository(&repo)
            .await
        {
            return Err(invalid_target());
        }
    }
    let full = full_ref_name(&address);
    if !repo.refs().iter().any(|r| r.full_name == full) {
        return Err(invalid_target());
    }
    if desired != Some(repo.favorites().contains(&full)) {
        state.repos.toggle_favorite(root, &full).await?;
    }
    Ok(())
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
    let _ = tauri_specta::Event::emit(&BranchesFetchingEvent { fetching: true }, app);
    let (total, failures) = fetch_open_repositories(state).await;
    let _ = tauri_specta::Event::emit(&BranchesFetchingEvent { fetching: false }, app);
    let _ = emit_state(app, state).await;
    if !failures.is_empty() {
        let title = if failures.len() < total {
            "Fetch partially failed"
        } else {
            "Fetch failed"
        };
        crate::events::emit_error_toast(
            app,
            title,
            format!(
                "Failed repositories: {}. See Git Console for details.",
                failures.join(", ")
            ),
        );
    }
    Ok(json!({ "failures": failures }))
}

async fn fetch_open_repositories(state: &AppState) -> (usize, Vec<String>) {
    let repos = state.repos.repositories();
    let total = repos.len();
    let mut failures = Vec::new();
    for repo in repos {
        let result = remote::fetch(
            &state.executor,
            repo.root(),
            &FetchRemote::All,
            false,
            &rebased_core::ops::engine::RunOptions::default(),
        )
        .await;
        if !matches!(result, Ok(result) if result.ok) {
            // A remote may include sensitive credentials in Git's error output.
            // Keep the user-facing summary and typed result to repository labels.
            failures.push(repo.name().to_owned());
        }
        // Even a failing --all may have fetched refs from one of its remotes.
        let _ = repo.refresh().await;
    }
    (total, failures)
}

async fn run_top(app: &AppHandle, state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let action =
        str_field(params, "action").ok_or_else(|| invalid("branches.runTop requires an action"))?;
    if action == "fetch" {
        return fetch_selected(state, params, None).await;
    }
    // The shell passes the repository of the popup; the active repository is
    // only the fallback (multi-repository workbenches).
    let root = crate::handlers::require_root(state, str_field(params, "root"))?;
    let root = crate::handlers::require_open_repo(state, &root)?;
    let action_id = log::command_id(&action);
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
        // Every top action opens its webview dialog through the host glue in
        // `handlers::ops` (Wave 2 plan 02a); the runs happen on `submit`.
        "updateProject" => {
            crate::handlers::ops::open_update_project_dialog(app, state, &root).await?;
            let _ = emit_state(app, state).await;
            Ok(Value::Null)
        }
        "pull" => {
            crate::handlers::ops::open_pull_dialog(app, state, &root).await?;
            let _ = emit_state(app, state).await;
            Ok(Value::Null)
        }
        "merge" => {
            crate::handlers::ops::open_merge_dialog(app, state, &root, None).await?;
            let _ = emit_state(app, state).await;
            Ok(Value::Null)
        }
        "rebase" => {
            crate::handlers::ops::open_rebase_dialog(app, state, &root).await?;
            let _ = emit_state(app, state).await;
            Ok(Value::Null)
        }
        "reset" => {
            crate::handlers::ops::open_reset_dialog(app, state, &root, None).await?;
            let _ = emit_state(app, state).await;
            Ok(Value::Null)
        }
        "manageRemotes" | "remotes" => {
            crate::handlers::ops::open_remotes_dialog(app, state, &root).await?;
            Ok(Value::Null)
        }
        "checkoutTagOrRevision" | "checkoutRevision" => {
            crate::handlers::ops::open_checkout_revision_dialog(app, state, &root).await?;
            let _ = emit_state(app, state).await;
            Ok(Value::Null)
        }
        "abortOperation" => {
            engine::abort_operation(&state.executor, std::path::Path::new(&root)).await?;
            let _ = emit_state(app, state).await;
            Ok(Value::Null)
        }
        "continueOperation" => {
            let Some(outcome) =
                crate::handlers::continue_with_feedback(app, state, std::path::Path::new(&root))
                    .await?
            else {
                return Ok(Value::Null);
            };
            dialog::open_conflicts_if_any(app, state, &root).await?;
            let _ = emit_state(app, state).await;
            Ok(crate::handlers::ops::outcome_json(&outcome))
        }
        "skipCommit" => {
            let outcome = engine::skip_commit(&state.executor, std::path::Path::new(&root)).await?;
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
        // No Push dialog was driven by the host before Wave 2: the Branches
        // "Push…" action and the toolbar Push button now open `ops.push`.
        "push" => {
            crate::handlers::ops::open_push_dialog(app, state, &root).await?;
            let _ = emit_state(app, state).await;
            Ok(Value::Null)
        }
        "createBranch" => {
            open_new_branch_dialog(app, state, &root, "", None).await?;
            Ok(Value::Null)
        }
        other => Err(invalid(format!("unknown top action {other:?}"))),
    }
}

pub(super) fn new_branch_names(
    repo: &rebased_core::repo::Repository,
) -> (Vec<String>, Vec<String>) {
    repo.refs()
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
        })
}

/// `ops.newBranch` dialog → `git branch` / `git checkout -b` (shared by the
/// Branches popup and general command entry points).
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
    let (locals, remotes) = new_branch_names(&repo);
    let current_branch = repo.info().branch.unwrap_or_else(|| "HEAD".to_owned());
    let start_label = from.as_deref().unwrap_or(&current_branch);
    let props = json!({
        "title": format!("New Branch from '{start_label}'"),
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
    // If no start point was selected, pin HEAD now, not at submission time.
    let from = match from {
        Some(from) => from,
        None => engine::rev_parse(&state.executor, repo.root(), "HEAD")
            .await
            .ok_or_else(|| invalid("The repository has no commit to branch from"))?,
    };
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
            let root = crate::handlers::require_open_repo(&state, &root)?;
            let options = branches::CreateBranchOptions {
                name: &name,
                from: Some(&from),
                checkout,
                overwrite,
                track: false,
                smart_policy: rebased_core::ops::engine::SmartPolicy::Smart,
            };
            let outcome = branches::create_branch(
                &state.executor,
                std::path::Path::new(&root),
                &options,
                Some(&state.store),
            )
            .await?;
            crate::handlers::ops::require_outcome_ok(&outcome)?;
            crate::handlers::ops::after_dialog_operation(&app, &state, &root).await;
            Ok(DialogStep::Resolve(json!({ "name": name })))
        })
    });
    let outcome = show_dialog(app, &state.dialogs, "ops.newBranch", props, Some(methods)).await?;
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
    let action =
        str_field(params, "action").ok_or_else(|| invalid("branches.runRef requires an action"))?;
    let tracked = log::command_id(&action) == "trackRemote";
    let checkout = log::command_id(&action) == "checkout";
    let update = log::command_id(&action) == "update";
    let compare = log::command_id(&action) == "compare";
    let integrate = matches!(
        log::command_id(&action),
        "mergeIntoCurrent" | "rebaseCurrentOnto" | "checkoutAndRebase" | "checkoutAndUpdate"
    );
    let local_edit = address.ref_type == BranchRefKind::Local
        && matches!(log::command_id(&action), "rename" | "delete");
    let push_tag = address.ref_type == BranchRefKind::Tag && log::command_id(&action) == "push";
    let favorite = log::command_id(&action) == "toggleFavorite";
    if (checkout || update || local_edit || integrate || compare || push_tag || favorite)
        && address.root.is_none()
    {
        return Err(invalid("Select a branch or tag in one repository."));
    }
    if log::command_id(&action) == "delete"
        && address.ref_type == BranchRefKind::Remote
        && address.root.is_none()
    {
        let message = "Select a remote branch in one repository.";
        crate::events::emit_error_toast(app, "Delete Remote Branch", message.into());
        return Err(invalid(message));
    }
    let root = match &address.root {
        Some(root) => root.clone(),
        None if tracked => {
            let message = "Select a local branch in one repository";
            crate::events::emit_error_toast(app, "Tracked Branch", message.into());
            return Err(invalid(message));
        }
        None => crate::handlers::require_root(state, None)?,
    };
    let args = ref_action_args(&address, &action, &root, params);
    let result = log::branch_action(app, state, &args, None).await;
    // Comparison is read-only and does not require rebuilding the popup model.
    if compare {
        return result;
    }
    if checkout || update || local_edit || integrate || push_tag {
        // The callers report rejections in the shell. The host refreshes the model.
        return result;
    }
    if let Err(error) = &result {
        if tracked {
            crate::events::emit_error_toast(app, "Tracked Branch", error.message.clone());
        }
    }
    let value = result?;
    let _ = emit_state(app, state).await;
    Ok(value)
}

/// `branches.runRef` → [`log::branch_action`] args: the Branches popup and the
/// log ref menus share one routing table, with the ref kind as a wire string.
fn ref_action_args(address: &RefAddress, action: &str, root: &str, params: &Value) -> Value {
    json!({
        "id": action,
        "name": address.name,
        "type": match address.ref_type {
            BranchRefKind::Local => "local",
            BranchRefKind::Remote => "remote",
            BranchRefKind::Tag => "tag",
        },
        "root": root,
        "currentBranch": str_field(params, "currentBranch"),
        "expectedHead": str_field(params, "expectedHead"),
        "expectedHash": str_field(params, "expectedHash"),
        "path": str_field(params, "path"),
        "arg": str_field(params, "arg"),
    })
}

// =====================================================================
// Stage 2A — strongly typed tauri-specta commands & events. `runTop` /
// `runRef` keep a controlled `serde_json::Value` result because the underlying
// operation outcome is genuinely polymorphic; every other command returns a
// `rebased_types` DTO or a small typed result struct.
// =====================================================================

/// `branches` / `state` — the full Branches model after every change.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct BranchesStateEvent {
    pub state: rebased_types::BranchesState,
}

/// `branches` / `fetching` — whether a fetch is running.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct BranchesFetchingEvent {
    pub fetching: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BranchesFetchResult {
    pub failures: Vec<String>,
}

/// The finite set of `branches.setSetting` keys (never a raw string).
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum BranchesSettingKey {
    SearchActions,
    GroupByDirectory,
    GroupByRepository,
    SyncControl,
    ShowRecent,
    ShowTags,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BranchesSetSettingParams {
    pub key: BranchesSettingKey,
    pub value: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BranchesRunTopParams {
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub name: Option<String>,
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BranchesRunRefParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    pub name: String,
    #[serde(rename = "type")]
    pub ref_type: rebased_types::BranchRefKind,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub current_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub expected_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub expected_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub arg: Option<String>,
}

#[tauri::command]
#[specta::specta]
pub async fn branches_ready(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
) -> Result<rebased_types::BranchesState, crate::rpc::RpcError> {
    let value = dispatch(&app, state.inner(), "ready", None).await?;
    typed_result(value, "branches.ready")
}

#[tauri::command]
#[specta::specta]
pub async fn branches_fetch(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
) -> Result<BranchesFetchResult, crate::rpc::RpcError> {
    let value = dispatch(&app, state.inner(), "fetch", None).await?;
    typed_result(value, "branches.fetch")
}

#[tauri::command]
#[specta::specta]
pub async fn branches_set_setting(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: BranchesSetSettingParams,
) -> Result<(), crate::rpc::RpcError> {
    dispatch(
        &app,
        state.inner(),
        "setSetting",
        Some(typed_params(&params, "branches.setSetting")?),
    )
    .await?;
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn branches_toggle_favorite(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: rebased_types::RefAddress,
) -> Result<(), crate::rpc::RpcError> {
    dispatch(
        &app,
        state.inner(),
        "toggleFavorite",
        Some(typed_params(&params, "branches.toggleFavorite")?),
    )
    .await?;
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn branches_run_top(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: BranchesRunTopParams,
) -> Result<serde_json::Value, crate::rpc::RpcError> {
    dispatch(
        &app,
        state.inner(),
        "runTop",
        Some(typed_params(&params, "branches.runTop")?),
    )
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn branches_ref_actions(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: rebased_types::RefAddress,
) -> Result<Vec<rebased_types::ActionItem>, crate::rpc::RpcError> {
    let value = dispatch(
        &app,
        state.inner(),
        "refActions",
        Some(typed_params(&params, "branches.refActions")?),
    )
    .await?;
    typed_result(value, "branches.refActions")
}

#[tauri::command]
#[specta::specta]
pub async fn branches_run_ref(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: BranchesRunRefParams,
) -> Result<serde_json::Value, crate::rpc::RpcError> {
    dispatch(
        &app,
        state.inner(),
        "runRef",
        Some(typed_params(&params, "branches.runRef")?),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support;
    use crate::test_state;
    use rebased_core::env::ShellEnv;
    use rebased_core::store::Store;
    use std::path::Path;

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
        // A blank name is not a ref either.
        assert!(parse_address(&json!({ "name": "   " })).is_err());
        let error = parse_address(&json!({})).unwrap_err();
        assert_eq!(error.code, "invalid");
        assert_eq!(error.message, "a ref name is required");
    }

    #[test]
    fn addresses_round_trip_the_frozen_ref_kinds() {
        let local = parse_address(&json!({ "name": "main", "type": "local" })).unwrap();
        assert_eq!(local.ref_type, BranchRefKind::Local);
        assert_eq!(local.root, None);
        let remote =
            parse_address(&json!({ "name": "origin/main", "type": "remote", "root": "/r" }))
                .unwrap();
        assert_eq!(remote.ref_type, BranchRefKind::Remote);
        assert_eq!(remote.root.as_deref(), Some("/r"));
        let tag = parse_address(&json!({ "name": "v1.0", "type": "tag" })).unwrap();
        assert_eq!(tag.ref_type, BranchRefKind::Tag);
        // An unknown kind is rejected instead of silently becoming a branch.
        assert!(parse_address(&json!({ "name": "main", "type": "weird" })).is_err());
    }

    /// `branches.setSetting` keys: every key of the persisted model is
    /// reachable, unknown keys are rejected.
    #[test]
    fn every_setting_key_is_addressable() {
        let mut settings = default_settings();
        for key in [
            "searchActions",
            "groupByDirectory",
            "groupByRepository",
            "syncControl",
            "showRecent",
            "showTags",
        ] {
            // Flip away from the default so a no-op would be visible.
            let before = serde_json::to_value(&settings).unwrap()[key]
                .as_bool()
                .unwrap_or(false);
            let flipped = !before;
            apply_setting(&mut settings, key, flipped).unwrap();
            assert_eq!(
                serde_json::to_value(&settings).unwrap()[key],
                serde_json::Value::Bool(flipped),
                "key {key}"
            );
        }
        let error = apply_setting(&mut settings, "nope", true).unwrap_err();
        assert_eq!(error.code, "invalid");
        assert!(error.message.contains("unknown branches setting"));
    }

    /// Corrupt persisted settings fall back to the frozen defaults instead of
    /// failing the whole Branches tab.
    #[test]
    fn unreadable_settings_fall_back_to_the_defaults() {
        let state = test_state();
        state.store.set_kv(SETTINGS_KEY, json!("garbage")).unwrap();
        assert_eq!(load_settings(&state), default_settings());
        // A partial object is not a `BranchesSettings` either.
        state
            .store
            .set_kv(SETTINGS_KEY, json!({ "showTags": 1 }))
            .unwrap();
        assert_eq!(load_settings(&state), default_settings());
        // A complete object wins.
        let mut saved = default_settings();
        saved.group_by_directory = true;
        save_settings(&state, &saved).unwrap();
        assert_eq!(load_settings(&state), saved);
    }

    /// `branches.runRef` args: the ref kind travels as a wire string and the
    /// optional action arguments stay absent when the caller omits them.
    #[test]
    fn run_ref_args_carry_the_ref_kind_and_the_action() {
        let address = RefAddress {
            root: Some("/r".into()),
            name: "feature".into(),
            ref_type: BranchRefKind::Local,
        };
        let args = ref_action_args(&address, "checkout", "/r", &json!({}));
        assert_eq!(args["id"], "checkout");
        assert_eq!(args["name"], "feature");
        assert_eq!(args["type"], "local");
        assert_eq!(args["root"], "/r");
        assert_eq!(args["currentBranch"], Value::Null);
        assert_eq!(args["path"], Value::Null);
        assert_eq!(args["arg"], Value::Null);
        let request: BranchesRunRefParams = serde_json::from_value(json!({
            "root":"/r","type":"tag","name":"feature","action":"checkout",
            "currentBranch":"main","expectedHead":"a".repeat(40),"expectedHash":"b".repeat(40),
        }))
        .unwrap();
        let params = typed_params(&request, "branches.runRef").unwrap();
        let args = ref_action_args(&parse_address(&params).unwrap(), "checkout", "/r", &params);
        assert_eq!(args["currentBranch"], "main");
        assert_eq!(args["expectedHead"], "a".repeat(40));
        assert_eq!(args["expectedHash"], "b".repeat(40));
        assert_eq!(args["type"], "tag");

        let args = ref_action_args(
            &address,
            "rename",
            "/r",
            &json!({ "arg": " renamed ", "path": "a.txt", "currentBranch": "main" }),
        );
        assert_eq!(args["arg"], "renamed");
        assert_eq!(args["path"], "a.txt");
        assert_eq!(args["currentBranch"], "main");

        for (kind, wire) in [
            (BranchRefKind::Local, "local"),
            (BranchRefKind::Remote, "remote"),
            (BranchRefKind::Tag, "tag"),
        ] {
            let address = RefAddress {
                root: None,
                name: "x".into(),
                ref_type: kind,
            };
            assert_eq!(
                ref_action_args(&address, "chart", "/r", &json!({}))["type"],
                wire
            );
        }
    }

    #[tokio::test]
    async fn fetch_updates_each_open_clone_from_its_own_remote_and_skips_closed_roots() {
        use test_support::git;

        let mut cleanup = test_support::Cleanup::new();
        let seed = cleanup.repo("fetch-seed");
        let base = cleanup.dir("fetch-scope").canonicalize().unwrap();
        let a = base.join("a/project");
        let b = base.join("b/project");
        let left = base.join("left.git");
        let right = base.join("right.git");
        let state = test_state();
        for (clone, remote) in [(&a, &left), (&b, &right)] {
            git(&seed, &["clone", "--bare", ".", remote.to_str().unwrap()]);
            git(
                &base,
                &["clone", remote.to_str().unwrap(), clone.to_str().unwrap()],
            );
            state.repos.open(clone).await.unwrap().unwrap();
        }
        let a_root = a.to_string_lossy().into_owned();
        let b_root = b.to_string_lossy().into_owned();
        state.set_active_root(Some(b_root.clone()));
        let has = |dir: &std::path::Path, name: &str| {
            let reference = format!("refs/remotes/origin/{name}");
            git(dir, &["for-each-ref", "--format=%(refname)", &reference]).trim() == reference
        };

        // The refs appear only after both same-named clones are open.
        git(&left, &["branch", "only-a"]);
        git(&right, &["branch", "only-b"]);
        assert!(!has(&a, "only-a") && !has(&b, "only-b"));
        assert_eq!(fetch_open_repositories(&state).await, (2, vec![]));
        assert!(has(&a, "only-a") && !has(&a, "only-b"));
        assert!(has(&b, "only-b") && !has(&b, "only-a"));
        assert_eq!(state.active_root(), Some(b_root.clone()));

        assert!(state.repos.close(&a_root));
        git(&left, &["branch", "after-close"]);
        git(&right, &["branch", "still-open"]);
        assert_eq!(fetch_open_repositories(&state).await, (1, vec![]));
        assert!(!has(&a, "after-close"));
        assert!(has(&b, "still-open"));
        assert_eq!(state.active_root(), Some(b_root));
    }

    #[tokio::test]
    async fn fetch_reports_only_failed_repositories_without_losing_successful_refs() {
        let mut cleanup = test_support::Cleanup::new();
        let ok = cleanup.repo("fetch-ok");
        let bad = cleanup.repo("fetch-bad");
        let source = cleanup.repo("fetch-source");
        let remote = cleanup.dir("fetch-remote");
        let expected = test_support::git(&source, &["rev-parse", "HEAD"]);
        test_support::git(&source, &["clone", "--bare", ".", remote.to_str().unwrap()]);
        test_support::git(&ok, &["remote", "add", "origin", remote.to_str().unwrap()]);
        let missing = remote.join("fake-credential-marker");
        test_support::git(
            &bad,
            &["remote", "add", "origin", missing.to_str().unwrap()],
        );
        let state = test_state();
        // The failure comes first: it must not short-circuit the successful fetch.
        state.repos.open(&bad).await.unwrap();
        state.repos.open(&ok).await.unwrap();

        let (total, failures) = fetch_open_repositories(&state).await;
        assert_eq!(total, 2);
        assert_eq!(failures, vec![bad.file_name().unwrap().to_str().unwrap()]);
        assert_eq!(
            test_support::git(&ok, &["rev-parse", "refs/remotes/origin/main"]),
            expected
        );
        let ok_root = ok.canonicalize().unwrap();
        assert!(state
            .repos
            .get(ok_root.to_str().unwrap())
            .unwrap()
            .refs()
            .iter()
            .any(|reference| reference.full_name == "refs/remotes/origin/main"));
    }

    /// `branches.ready` over a real repository: the row, the current branch
    /// and the settings flow through `build_state`.
    #[tokio::test]
    async fn build_state_reports_the_open_repositories() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("branches-state");
        test_support::git(&dir, &["branch", "feature"]);
        test_support::git(&dir, &["tag", "v1.0"]);
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();

        // No repository open: no rows, no operations, the defaults intact.
        let empty = build_state(&state).await.unwrap();
        assert!(empty.repos.is_empty());
        assert!(empty.common.is_empty());
        assert!(!empty.sync);
        // The top actions are repository independent (Update, Commit, Push…).
        assert!(empty
            .top
            .iter()
            .any(|a| a.action.as_deref() == Some("ideagittool.commit")));
        assert_eq!(empty.settings, default_settings());

        state.repos.open(Path::new(&root)).await.unwrap();
        let model = build_state(&state).await.unwrap();
        assert_eq!(model.repos.len(), 1);
        let row = &model.repos[0];
        assert_eq!(row.root, root);
        assert_eq!(row.branch.as_deref(), Some("main"));
        assert!(row
            .refs
            .iter()
            .any(|r| r.name == "feature" && r.ref_type == BranchRefKind::Local));
        assert!(row
            .refs
            .iter()
            .any(|r| r.name == "v1.0" && r.ref_type == BranchRefKind::Tag));
        // `main` is a default favorite, so the popup pins it.
        let main = row.refs.iter().find(|r| r.name == "main").unwrap();
        assert!(main.current.unwrap_or(false));
        assert!(main.favorite.unwrap_or(false));
        assert_eq!(main.full_name, "refs/heads/main");
        // A single repository never activates synchronous control.
        assert!(!model.sync);
        assert!(model.common.is_empty());
        assert!(!model.fetching);
        test_support::assert_clean(&dir);
    }

    #[tokio::test]
    async fn my_branches_matches_exclusive_authors_per_clone_not_shared_names() {
        if !test_support::isolated("handlers::branches::tests::my_branches_matches_exclusive_authors_per_clone_not_shared_names"){return;}
        let mut cleanup = test_support::Cleanup::new();
        let a = cleanup.repo("mine-a").canonicalize().unwrap();
        let b = cleanup.repo("mine-b").canonicalize().unwrap();
        let state = test_state();
        for root in [&a, &b] {
            let run = |args: &[&str]| test_support::git(root, args);
            let me = if root == &a {
                "alpha@example.com"
            } else {
                "beta@example.com"
            };
            run(&["config", "user.email", me]);
            run(&["switch", "-c", "feature/x"]);
            if root == &a {
                run(&[
                    "commit",
                    "--allow-empty",
                    "--author",
                    "Test <other@example.com>",
                    "-m",
                    "same name, different address",
                ]);
            }
            run(&[
                "commit",
                "--allow-empty",
                "--author",
                &format!("Alias <{me}>"),
                "-m",
                "own tip",
            ]);
            // Its own tracking ref also contains the branch: it must not
            // hide a co-author by reducing the query to the branch tip.
            run(&["remote", "add", "origin", root.to_str().unwrap()]);
            run(&["update-ref", "refs/remotes/origin/feature/x", "HEAD"]);
            run(&["branch", "--set-upstream-to=origin/feature/x", "feature/x"]);
            // The similarly named local branch must not consume the remote's exclusion.
            run(&["branch", "origin/feature/x", "main"]);
            run(&["switch", "main"]);
            if root == &b {
                run(&["switch", "-c", "not-mine"]);
                run(&[
                    "commit",
                    "--allow-empty",
                    "--author",
                    "Test <alpha@example.com>",
                    "-m",
                    "author configured in A only",
                ]);
                run(&["switch", "main"]);
            }
            run(&["tag", "feature/x"]);
            run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
            state.repos.open(root).await.unwrap().unwrap();
        }
        let init = log::open_tab(&state, json!({"repoRoots":[a,b],"mode":"log","multi":true}))
            .await
            .unwrap();
        let tab = state.log.tab(init["tabId"].as_str().unwrap()).unwrap();
        assert_eq!(
            tab.my_branches().await.unwrap(),
            vec![format!("{}\0refs/heads/feature/x", b.display())]
        );
        test_support::git(&b, &["config", "--unset", "user.name"]);
        test_support::git(&b, &["config", "--unset", "user.email"]);
        assert!(
            tab.my_branches().await.unwrap().is_empty(),
            "never borrow author configuration from clone A"
        );
    }

    #[tokio::test]
    async fn favorites_are_exact_per_clone_and_namespace_after_reopening() {
        if !test_support::isolated("handlers::branches::tests::favorites_are_exact_per_clone_and_namespace_after_reopening"){return;}
        let mut cleanup = test_support::Cleanup::new();
        let a = cleanup.repo("fav-a").canonicalize().unwrap();
        let b = cleanup.repo("fav-b").canonicalize().unwrap();
        let state = test_state();
        for root in [&a, &b] {
            let run = |args: &[&str]| test_support::git(root, args);
            run(&["branch", "topic"]);
            run(&["branch", "origin/topic"]);
            run(&["tag", "topic"]);
            run(&["update-ref", "refs/remotes/origin/topic", "HEAD"]);
            state.repos.open(root).await.unwrap().unwrap();
        }
        let readonly = |root: &Path| {
            (
                test_support::git(root, &["show-ref", "--head"]),
                std::fs::read(root.join(".git/config")).unwrap(),
                test_support::git(root, &["ls-files", "--stage"]),
                std::fs::read(root.join("a.txt")).unwrap(),
            )
        };
        let before = (readonly(&a), readonly(&b), load_settings(&state));
        state.set_active_root(Some(a.to_string_lossy().into_owned()));
        let open = log::open_tab(&state, json!({"repoRoot":b,"mode":"log"}))
            .await
            .unwrap();
        let tab = open["tabId"].as_str();
        let mark =
            |root: &Path, arg: &str| json!({"root":root,"type":"local","name":"topic","arg":arg});
        for bad in [
            json!({"type":"local","name":"topic"}),
            json!({"root":b,"type":"tag","name":"topic"}),
            json!({"root":b,"type":"local","name":"missing"}),
            mark(&a, "add"),
        ] {
            assert!(favorite(&state, &bad, tab).await.is_err());
        }
        let common = |tree: &rebased_types::BranchesState| {
            tree.common
                .iter()
                .find(|r| r.full_name == "refs/heads/topic")
                .unwrap()
                .favorite
                .unwrap_or(false)
        };
        let model = build_state(&state).await.unwrap();
        assert!(model.sync && !common(&model));
        for _ in 0..2 {
            favorite(&state, &mark(&b, "add"), tab).await.unwrap();
        }
        let remote = json!({"root":b,"type":"remote","name":"origin/topic","arg":"add"});
        favorite(&state, &remote, None).await.unwrap();
        assert!(!common(&build_state(&state).await.unwrap()));
        favorite(&state, &mark(&a, "add"), None).await.unwrap();
        assert!(common(&build_state(&state).await.unwrap()));
        favorite(&state, &mark(&a, "remove"), None).await.unwrap();
        let reopened = state_sharing_store(Arc::clone(&state.store));
        for root in [&a, &b] {
            let repo = reopened.repos.open(root).await.unwrap().unwrap();
            let favorites = repo.favorites();
            assert_eq!(favorites.contains("refs/heads/topic"), root == &b);
            assert_eq!(favorites.contains("refs/remotes/origin/topic"), root == &b);
            assert!(!favorites.contains("refs/heads/origin/topic"));
            assert!(!favorites.contains("refs/tags/topic"));
        }
        assert_eq!(
            (readonly(&a), readonly(&b), load_settings(&reopened)),
            before
        );
    }

    /// Favorites are persisted under `favorites:<root>`: a second `AppState`
    /// sharing the store (the next app launch) sees the toggled ref.
    #[tokio::test]
    async fn favorites_are_persisted_through_the_store() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("branches-favorites");
        test_support::git(&dir, &["branch", "feature"]);
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        state.repos.open(Path::new(&root)).await.unwrap();

        state
            .repos
            .toggle_favorite(&root, "refs/heads/main")
            .await
            .unwrap();
        state
            .repos
            .toggle_favorite(&root, "refs/heads/feature")
            .await
            .unwrap();
        let model = build_state(&state).await.unwrap();
        let favorite_of = |model: &rebased_types::BranchesState, name: &str| {
            model.repos[0]
                .refs
                .iter()
                .find(|r| r.name == name)
                .and_then(|r| r.favorite)
                .unwrap_or(false)
        };
        assert!(!favorite_of(&model, "main"));
        assert!(favorite_of(&model, "feature"));

        // A fresh state over the same store reloads the list from the KV.
        let reopened = state_sharing_store(Arc::clone(&state.store));
        reopened.repos.open(Path::new(&root)).await.unwrap();
        let model = build_state(&reopened).await.unwrap();
        assert!(!favorite_of(&model, "main"));
        assert!(favorite_of(&model, "feature"));
        test_support::assert_clean(&dir);
    }

    /// `worktree.open` only opens directories that `git worktree list`
    /// reports; nothing else is ever passed to the opener.
    #[tokio::test]
    async fn worktree_open_requires_a_reported_worktree() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("branches-worktree");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        state.repos.open(Path::new(&root)).await.unwrap();

        // Neither a path nor a branch: the caller is told what is missing.
        let error = open_worktree_path(&state, &root, &json!({}))
            .await
            .unwrap_err();
        assert_eq!(error.code, "notFound");
        assert_eq!(error.message, "worktree.open requires a path or a branch");

        // A path that `git worktree list` does not report is refused.
        let error = open_worktree_path(&state, &root, &json!({ "path": "/tmp/elsewhere" }))
            .await
            .unwrap_err();
        assert_eq!(error.code, "notFound");
        assert_eq!(error.message, "no worktree at /tmp/elsewhere");

        // A branch that no worktree reports is not a worktree to open.
        let error = open_worktree_path(&state, &root, &json!({ "branch": "no-such-branch" }))
            .await
            .unwrap_err();
        assert_eq!(error.code, "notFound");
        assert!(error
            .message
            .contains("not checked out in another worktree"));
        test_support::assert_clean(&dir);
    }

    /// A non-successful worktree creation maps onto the `invalid` wire code
    /// with the git message.
    #[test]
    fn worktree_creation_failures_become_invalid_errors() {
        let error = outcome_error(&engine::OperationOutcome::Error {
            output: String::new(),
            error: rebased_core::error::GitError {
                repo_root: None,
                args: vec!["worktree".into(), "add".into()],
                exit_code: Some(128),
                stdout: String::new(),
                stderr: "fatal: already exists".into(),
                message: "already exists".into(),
            },
        });
        assert_eq!(error.code, "invalid");
        assert_eq!(error.message, "already exists");

        let error = outcome_error(&engine::OperationOutcome::Success {
            output: "done".into(),
        });
        assert_eq!(error.code, "invalid");
        assert_eq!(error.message, "done");
    }

    /// A second `AppState` over an existing store (the next app launch).
    fn state_sharing_store(store: Arc<Store>) -> AppState {
        let shell_env = ShellEnv {
            path: std::ffi::OsString::from("/usr/bin:/bin"),
            ssh_auth_sock: None,
            gnupg_home: None,
        };
        let shelf_dir = test_support::temp_dir("shelves-shared");
        AppState::new(
            shelf_dir.clone(),
            store,
            shell_env,
            shelf_dir,
            "rebased-tauri-test-workspace",
        )
        .expect("shared test state")
    }
}
