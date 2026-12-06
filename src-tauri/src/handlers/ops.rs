//! `ops` namespace: standalone Git operations (push / pull / fetch / Update
//! Project / merge / rebase / interactive rebase / reset / branches / tags /
//! worktrees / remotes / clone / init / ongoing-operation control).
//!
//! Operations that may stop with conflicts call
//! [`dialog::open_conflicts_if_any`] afterwards, so the iterative Conflicts
//! dialog pops up automatically (docs/CONTRACTS.md §6 flow).

use std::path::{Path, PathBuf};

use rebased_core::ops::engine::{
    self, OperationOutcome, RunOptions, SmartPolicy, StashSaver,
};
use rebased_core::ops::history::{self, InteractiveRebaseOptions};
use rebased_core::ops::rebase_editor::{self, RebaseEntry};
use rebased_core::ops::remote::{self, FetchRemote, PullOptions, PushForce, PushSpec, PushTags};
use rebased_core::ops::update::{self, CleanWorkingTreePolicy, UpdateMethodChoice};
use rebased_core::ops::worktrees;
use rebased_core::ops::branches;
use rebased_core::ops::main_menu::{self, MenuEntry, MenuContext};
use rebased_types::ops::RebaseTodoItem;
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::AppHandle;

use crate::errors::{
    bool_field, invalid, parse_value, str_field, str_list_field, to_json, unknown_method,
};
use crate::handlers::dialog;
use crate::handlers::{args_root, require_repo, require_root};
use crate::rpc::RpcError;
use crate::AppState;

/// Dispatches `ops.*`.
pub async fn dispatch(
    app: &AppHandle,
    state: &AppState,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    let params = params.unwrap_or(Value::Null);
    match method {
        "push" => push(app, state, params).await,
        "pull" => pull(app, state, params).await,
        "fetch" => fetch(state, params).await,
        "updateProject" => update_project(app, state, params).await,
        "merge" => merge(app, state, params).await,
        "rebase" => rebase(app, state, params).await,
        "interactiveRebase" => interactive_rebase(app, state, params).await,
        "rebaseCommits" => rebase_commits(state, params).await,
        "resetHead" => reset_head(app, state, params).await,
        "createBranch" => create_branch(app, state, params).await,
        "createTag" => create_tag(state, params).await,
        "worktrees" => worktrees_op(state, params).await,
        "remotes" => remotes_op(state, params).await,
        "clone" => clone_repo(state, params).await,
        "init" => init_repo(state, params).await,
        "abortOperation" => abort_operation(app, state, params).await,
        "continueOperation" => continue_operation(app, state, params).await,
        "skipCommit" => skip_commit(app, state, params).await,
        "resetToRemote" => reset_to_remote(state, params).await,
        "mainMenu" => main_menu(state, params).await,
        other => Err(unknown_method("ops", other)),
    }
}

// ---------------------------------------------------------------- push / pull / fetch

async fn push(app: &AppHandle, state: &AppState, params: Value) -> Result<Value, RpcError> {
    let (root, repo) = require_repo(state, str_field(&params, "root"))?;
    let spec_p: PushParams = if params.is_null() {
        PushParams::default()
    } else {
        parse_value(params.clone(), "ops.push")?
    };
    let branch = spec_p
        .source
        .clone()
        .or_else(|| repo.info().branch)
        .ok_or_else(|| invalid("ops.push: detached HEAD needs an explicit source"))?;
    let remotes = remote::list_remotes(&state.executor, Path::new(&root)).await?;
    let remote_name = spec_p
        .remote
        .clone()
        .or_else(|| remote::default_remote(&remotes))
        .ok_or_else(|| invalid("ops.push: the repository has no remote"))?;
    let spec = PushSpec {
        remote: remote_name,
        source: branch.clone(),
        target: spec_p.target.clone().unwrap_or(branch),
        force: spec_p.force.as_deref().map(|f| match f {
            "force" => PushForce::Force,
            _ => PushForce::Lease,
        }),
        tags: spec_p.tags.as_deref().map(|t| match t {
            "all" => PushTags::All,
            _ => PushTags::Current,
        }),
        no_verify: spec_p.no_verify,
        set_upstream: spec_p.set_upstream,
    };
    let outcome = remote::push(&state.executor, Path::new(&root), &spec, &RunOptions::default())
        .await?;
    dialog::open_conflicts_if_any(app, state, &root).await?;
    Ok(json!({
        "ok": outcome.is_ok(),
        "status": format!("{:?}", outcome.status),
        "needsUpdate": outcome.needs_update,
        "refs": outcome.refs.iter().map(|r| json!({
            "flag": r.flag, "from": r.from, "to": r.to, "summary": r.summary,
        })).collect::<Vec<_>>(),
        "output": outcome.output,
        "error": outcome.error.map(|e| e.message),
    }))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PushParams {
    remote: Option<String>,
    source: Option<String>,
    target: Option<String>,
    force: Option<String>,
    tags: Option<String>,
    #[serde(default)]
    no_verify: bool,
    #[serde(default)]
    set_upstream: bool,
}

async fn pull(app: &AppHandle, state: &AppState, params: Value) -> Result<Value, RpcError> {
    let (root, repo) = require_repo(state, str_field(&params, "root"))?;
    let branch = str_field(&params, "branch")
        .or_else(|| repo.info().branch)
        .ok_or_else(|| invalid("ops.pull: detached HEAD needs an explicit branch"))?;
    let remotes = remote::list_remotes(&state.executor, Path::new(&root)).await?;
    let remote_name = str_field(&params, "remote")
        .or_else(|| remote::default_remote(&remotes))
        .ok_or_else(|| invalid("ops.pull: the repository has no remote"))?;
    let options = PullOptions {
        rebase: bool_field(&params, "rebase"),
        ff_only: bool_field(&params, "ffOnly"),
        autostash: bool_field(&params, "autostash"),
    };
    let result = remote::pull(
        &state.executor,
        Path::new(&root),
        &remote_name,
        &branch,
        &options,
        &RunOptions::default(),
    )
    .await?;
    dialog::open_conflicts_if_any(app, state, &root).await?;
    Ok(json!({
        "outcome": outcome_json(&result.outcome),
        "before": result.before,
        "after": result.after,
        "commits": result.commits,
        "files": result.files,
    }))
}

async fn fetch(state: &AppState, params: Value) -> Result<Value, RpcError> {
    let root = require_root(state, str_field(&params, "root"))?;
    let remote_name = str_field(&params, "remote");
    let remote = match remote_name {
        Some(name) => FetchRemote::One(name),
        None => FetchRemote::All,
    };
    let result = remote::fetch(
        &state.executor,
        Path::new(&root),
        &remote,
        bool_field(&params, "prune"),
        &RunOptions::default(),
    )
    .await?;
    let repo = state.repos.get(&root);
    if let Some(repo) = repo {
        let _ = repo.refresh().await;
    }
    Ok(json!({
        "ok": result.ok,
        "output": result.output,
        "error": result.error.map(|e| e.message),
    }))
}

// ---------------------------------------------------------------- update project

async fn update_project(
    app: &AppHandle,
    state: &AppState,
    params: Value,
) -> Result<Value, RpcError> {
    let roots: Vec<PathBuf> = {
        let explicit = str_list_field(&params, "roots");
        if explicit.is_empty() {
            match str_field(&params, "root") {
                Some(root) => vec![PathBuf::from(require_root(state, Some(root))?)],
                None => crate::handlers::repo_roots(state)
                    .into_iter()
                    .map(PathBuf::from)
                    .collect(),
            }
        } else {
            explicit.into_iter().map(PathBuf::from).collect()
        }
    };
    if roots.is_empty() {
        return Err(invalid("ops.updateProject: no repository is open"));
    }
    let choice = match str_field(&params, "method").as_deref() {
        Some("merge") => UpdateMethodChoice::Merge,
        Some("rebase") => UpdateMethodChoice::Rebase,
        _ => UpdateMethodChoice::BranchDefault,
    };
    let policy = match str_field(&params, "policy").as_deref() {
        Some("stash") => CleanWorkingTreePolicy::Stash,
        Some("shelve") => CleanWorkingTreePolicy::Shelve,
        _ => CleanWorkingTreePolicy::AutoStash,
    };
    let results =
        update::update_project(&state.executor, &roots, choice, policy, None).await?;
    for result in &results {
        dialog::open_conflicts_if_any(app, state, &result.root).await?;
    }
    Ok(to_json(&serde_json::json!({
        "results": results.iter().map(|r| json!({
            "root": r.root,
            "name": r.name,
            "commits": r.result.commits,
            "files": r.result.files,
            "before": r.result.before,
            "after": r.result.after,
            "savedChangesKept": r.result.saved_changes_kept,
            "outcome": update_outcome_json(&r.result.outcome),
        })).collect::<Vec<_>>(),
    }))?)
}

fn update_outcome_json(outcome: &update::UpdateOutcome) -> Value {
    match outcome {
        update::UpdateOutcome::Operation(op) => outcome_json(op),
        update::UpdateOutcome::Skipped { reason } => {
            json!({ "status": "skipped", "reason": reason })
        }
    }
}

// ---------------------------------------------------------------- merge / rebase

async fn merge(app: &AppHandle, state: &AppState, params: Value) -> Result<Value, RpcError> {
    let (root, _repo) = require_repo(state, str_field(&params, "root"))?;
    let branch = str_field(&params, "branch")
        .or_else(|| str_field(&params, "revision"))
        .ok_or_else(|| invalid("ops.merge requires a branch or revision"))?;
    let options = history::MergeBranchOptions {
        message: str_field(&params, "message"),
        no_commit: bool_field(&params, "noCommit"),
        squash: bool_field(&params, "squash"),
        no_ff: bool_field(&params, "noFf"),
        smart_policy: SmartPolicy::Smart,
    };
    let mut saver = StashSaver::new(true);
    let outcome = history::merge_branch(
        &state.executor,
        Path::new(&root),
        &branch,
        &options,
        &mut saver,
    )
    .await?;
    dialog::open_conflicts_if_any(app, state, &root).await?;
    Ok(outcome_json(&outcome))
}

/// Flags of the Rebase dialog. The dialog submits `options: string[]`
/// (`--root`, `--update-refs`, `--rebase-merges`, `--interactive`), direct
/// RPC calls use the boolean fields. `root` is **always** the repository
/// path: the `--root` flag is read from `rebaseRoot` / the `"root"` option
/// and never from the `root` key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RebaseFlags {
    pub root: bool,
    pub update_refs: bool,
    pub rebase_merges: bool,
    pub interactive: bool,
    pub autosquash: bool,
}

impl RebaseFlags {
    pub fn from_params(params: &Value) -> RebaseFlags {
        let options: Vec<&str> = params
            .get("options")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let has = |name: &str| options.contains(&name);
        RebaseFlags {
            root: bool_field(params, "rebaseRoot") || has("root"),
            update_refs: bool_field(params, "updateRefs") || has("update-refs"),
            rebase_merges: bool_field(params, "rebaseMerges") || has("rebase-merges"),
            interactive: bool_field(params, "interactive") || has("interactive"),
            autosquash: bool_field(params, "autosquash") || has("autosquash"),
        }
    }
}

async fn rebase(app: &AppHandle, state: &AppState, params: Value) -> Result<Value, RpcError> {
    let (root, _repo) = require_repo(state, str_field(&params, "root"))?;
    let flags = RebaseFlags::from_params(&params);
    if flags.interactive {
        // The dialog edits the todo list of `upstream..HEAD` first.
        let base = str_field(&params, "upstream").or_else(|| str_field(&params, "onto"));
        crate::handlers::log::open_interactive_rebase_dialog(app, state, &root, base.as_deref())
            .await?;
        return Ok(Value::Null);
    }
    let upstream = match str_field(&params, "upstream").or_else(|| str_field(&params, "onto")) {
        Some(upstream) => upstream,
        // `git rebase --root` takes no upstream argument at all.
        None if flags.root => "HEAD".to_string(),
        None => return Err(invalid("ops.rebase requires an upstream revision")),
    };
    let options = history::RebaseBranchOptions {
        onto: str_field(&params, "onto"),
        switch_branch: str_field(&params, "branch"),
        interactive: false,
        update_refs: flags.update_refs,
        rebase_merges: flags.rebase_merges,
        autosquash: flags.autosquash,
        root: flags.root,
        entries: Vec::new(),
        sequence_editor: None,
    };
    let mut saver = StashSaver::new(true);
    let outcome = history::rebase_branch(
        &state.executor,
        Path::new(&root),
        &upstream,
        &options,
        &mut saver,
    )
    .await?;
    dialog::open_conflicts_if_any(app, state, &root).await?;
    Ok(outcome_json(&outcome))
}

async fn interactive_rebase(
    app: &AppHandle,
    state: &AppState,
    params: Value,
) -> Result<Value, RpcError> {
    let (root, _repo) = require_repo(state, str_field(&params, "root"))?;
    let items: Vec<RebaseTodoItem> = params
        .get("entries")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| invalid(format!("invalid rebase entries: {e}")))?
        .unwrap_or_default();
    if items.is_empty() {
        return Err(invalid("ops.interactiveRebase requires entries"));
    }
    let entries: Vec<RebaseEntry> = rebase_editor::entries_from_todo_items(&items);
    let options = InteractiveRebaseOptions {
        rebase_merges: bool_field(&params, "rebaseMerges"),
        autostash: params
            .get("autostash")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        ..InteractiveRebaseOptions::default()
    };
    let base = str_field(&params, "base");
    let outcome = history::interactive_rebase(
        &state.executor,
        Path::new(&root),
        base.as_deref(),
        entries,
        &options,
    )
    .await?;
    dialog::open_conflicts_if_any(app, state, &root).await?;
    Ok(outcome_json(&outcome))
}

async fn rebase_commits(state: &AppState, params: Value) -> Result<Value, RpcError> {
    let (root, _repo) = require_repo(state, str_field(&params, "root"))?;
    let base = str_field(&params, "base");
    let commits =
        history::load_rebase_commits(&state.executor, Path::new(&root), base.as_deref()).await?;
    Ok(json!(commits
        .iter()
        .map(|c| json!({
            "hash": c.hash,
            "parents": c.parents,
            "author": c.author,
            "date": c.date,
            "subject": c.subject,
            "body": c.body,
        }))
        .collect::<Vec<_>>()))
}

async fn reset_head(app: &AppHandle, state: &AppState, params: Value) -> Result<Value, RpcError> {
    let (root, _repo) = require_repo(state, str_field(&params, "root"))?;
    let mode = match str_field(&params, "mode").as_deref() {
        Some("soft") => history::ResetMode::Soft,
        Some("hard") => history::ResetMode::Hard,
        Some("keep") => history::ResetMode::Keep,
        _ => history::ResetMode::Mixed,
    };
    let target = str_field(&params, "target").unwrap_or_else(|| "HEAD".to_string());
    let outcome = history::reset_head(&state.executor, Path::new(&root), mode, &target).await?;
    dialog::open_conflicts_if_any(app, state, &root).await?;
    Ok(outcome_json(&outcome))
}

// ---------------------------------------------------------------- branches / tags

async fn create_branch(
    app: &AppHandle,
    state: &AppState,
    params: Value,
) -> Result<Value, RpcError> {
    let (root, _repo) = require_repo(state, str_field(&params, "root"))?;
    let name = str_field(&params, "name").ok_or_else(|| invalid("ops.createBranch requires a name"))?;
    let from = str_field(&params, "from");
    let options = branches::CreateBranchOptions {
        name: &name,
        from: from.as_deref(),
        checkout: params
            .get("checkout")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        overwrite: bool_field(&params, "overwrite"),
        track: params
            .get("track")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        smart_policy: SmartPolicy::Smart,
    };
    let outcome =
        branches::create_branch(&state.executor, Path::new(&root), &options, Some(&state.store))
            .await?;
    dialog::open_conflicts_if_any(app, state, &root).await?;
    Ok(outcome_json(&outcome))
}

async fn create_tag(state: &AppState, params: Value) -> Result<Value, RpcError> {
    let (root, _repo) = require_repo(state, str_field(&params, "root"))?;
    let name = str_field(&params, "name").ok_or_else(|| invalid("ops.createTag requires a name"))?;
    let message = str_field(&params, "message");
    let commit = str_field(&params, "commit");
    history::create_tag(
        &state.executor,
        Path::new(&root),
        &name,
        message.as_deref(),
        commit.as_deref(),
        bool_field(&params, "force"),
    )
    .await?;
    Ok(Value::Null)
}

// ---------------------------------------------------------------- worktrees / remotes

async fn worktrees_op(state: &AppState, params: Value) -> Result<Value, RpcError> {
    let (root, _repo) = require_repo(state, str_field(&params, "root"))?;
    let root_path = Path::new(&root);
    match str_field(&params, "op").as_deref().unwrap_or("list") {
        "list" => {
            let list = worktrees::list_worktrees(&state.executor, root_path).await;
            to_json(&list.iter().map(|w| w.info()).collect::<Vec<_>>())
        }
        "create" => {
            let request = worktrees::CreateWorktreeRequest {
                path: str_field(&params, "path")
                    .ok_or_else(|| invalid("ops.worktrees.create requires a path"))?,
                reference: str_field(&params, "reference").unwrap_or_else(|| "HEAD".into()),
                new_branch: str_field(&params, "branch"),
                force: bool_field(&params, "force"),
            };
            let outcome = worktrees::create_worktree(
                &state.executor,
                root_path,
                &request,
                &RunOptions::default(),
            )
            .await?;
            Ok(outcome_json(&outcome))
        }
        "remove" => {
            let path = str_field(&params, "path")
                .ok_or_else(|| invalid("ops.worktrees.remove requires a path"))?;
            let outcome = worktrees::remove_worktree(
                &state.executor,
                root_path,
                &path,
                bool_field(&params, "force"),
                &RunOptions::default(),
            )
            .await?;
            Ok(outcome_json(&outcome))
        }
        "prune" => {
            worktrees::prune_worktrees(&state.executor, root_path).await?;
            Ok(Value::Null)
        }
        "lock" => {
            let path = str_field(&params, "path")
                .ok_or_else(|| invalid("ops.worktrees.lock requires a path"))?;
            worktrees::set_worktree_lock(
                &state.executor,
                root_path,
                &path,
                params
                    .get("lock")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                str_field(&params, "reason").as_deref(),
            )
            .await?;
            Ok(Value::Null)
        }
        other => Err(invalid(format!("ops.worktrees: unknown op {other:?}"))),
    }
}

async fn remotes_op(state: &AppState, params: Value) -> Result<Value, RpcError> {
    let (root, _repo) = require_repo(state, str_field(&params, "root"))?;
    let root_path = Path::new(&root);
    match str_field(&params, "op").as_deref().unwrap_or("list") {
        "list" => to_json(&remote::list_remotes(&state.executor, root_path).await?),
        "add" => {
            let name = str_field(&params, "name")
                .ok_or_else(|| invalid("ops.remotes.add requires a name"))?;
            let url = str_field(&params, "url")
                .ok_or_else(|| invalid("ops.remotes.add requires a url"))?;
            remote::add_remote(&state.executor, root_path, &name, &url).await?;
            Ok(Value::Null)
        }
        "edit" => {
            let old = str_field(&params, "oldName")
                .or_else(|| str_field(&params, "name"))
                .ok_or_else(|| invalid("ops.remotes.edit requires the current name"))?;
            let new_name = str_field(&params, "name").unwrap_or_else(|| old.clone());
            let url = str_field(&params, "url").unwrap_or_default();
            remote::edit_remote(&state.executor, root_path, &old, &new_name, &url).await?;
            Ok(Value::Null)
        }
        "remove" => {
            let name = str_field(&params, "name")
                .ok_or_else(|| invalid("ops.remotes.remove requires a name"))?;
            remote::remove_remote(&state.executor, root_path, &name).await?;
            Ok(Value::Null)
        }
        other => Err(invalid(format!("ops.remotes: unknown op {other:?}"))),
    }
}

async fn clone_repo(state: &AppState, params: Value) -> Result<Value, RpcError> {
    let url = str_field(&params, "url").ok_or_else(|| invalid("ops.clone requires a url"))?;
    let dir = str_field(&params, "dir").ok_or_else(|| invalid("ops.clone requires a dir"))?;
    let depth = params.get("depth").and_then(Value::as_u64).map(|d| d as u32);
    remote::clone_repo(
        &state.executor,
        &url,
        Path::new(&dir),
        depth,
        &RunOptions::default(),
    )
    .await?;
    let summary = crate::handlers::app::open_repo(state, &dir).await?;
    Ok(summary)
}

async fn init_repo(state: &AppState, params: Value) -> Result<Value, RpcError> {
    let dir = str_field(&params, "dir").ok_or_else(|| invalid("ops.init requires a dir"))?;
    remote::init_repo(&state.executor, Path::new(&dir)).await?;
    crate::handlers::app::open_repo(state, &dir).await
}

// ---------------------------------------------------------------- ongoing operation

async fn abort_operation(
    _app: &AppHandle,
    state: &AppState,
    params: Value,
) -> Result<Value, RpcError> {
    let root = args_root(state, &params)?;
    engine::abort_operation(&state.executor, Path::new(&root)).await?;
    Ok(Value::Null)
}

async fn continue_operation(
    app: &AppHandle,
    state: &AppState,
    params: Value,
) -> Result<Value, RpcError> {
    let root = args_root(state, &params)?;
    let outcome = engine::continue_operation(&state.executor, Path::new(&root)).await?;
    dialog::open_conflicts_if_any(app, state, &root).await?;
    Ok(outcome_json(&outcome))
}

async fn skip_commit(
    app: &AppHandle,
    state: &AppState,
    params: Value,
) -> Result<Value, RpcError> {
    let root = args_root(state, &params)?;
    let outcome = engine::skip_commit(&state.executor, Path::new(&root)).await?;
    dialog::open_conflicts_if_any(app, state, &root).await?;
    Ok(outcome_json(&outcome))
}

async fn reset_to_remote(state: &AppState, params: Value) -> Result<Value, RpcError> {
    let (root, _repo) = require_repo(state, str_field(&params, "root"))?;
    let result = update::reset_to_remote_branch(
        &state.executor,
        Path::new(&root),
        bool_field(&params, "force"),
    )
    .await?;
    Ok(json!({
        "outcome": update_outcome_json(&result.outcome),
        "before": result.before,
        "after": result.after,
    }))
}

async fn main_menu(state: &AppState, _params: Value) -> Result<Value, RpcError> {
    let root = state.active_root();
    let context = MenuContext {
        root: root.clone(),
        mac: cfg!(target_os = "macos"),
        ..MenuContext::default()
    };
    let items = main_menu::main_menu_items(&context);
    Ok(menu_items_json(&items))
}

fn menu_items_json(items: &[MenuEntry]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|entry| match entry {
                MenuEntry::Item {
                    label,
                    command,
                    icon,
                    shortcut,
                    root,
                } => json!({
                    "type": "item",
                    "label": label,
                    "command": command,
                    "icon": icon,
                    "shortcut": shortcut,
                    "root": root,
                }),
                MenuEntry::Submenu { label, children } => json!({
                    "type": "submenu",
                    "label": label,
                    "children": menu_items_json(children),
                }),
                MenuEntry::Separator { label } => json!({
                    "type": "separator",
                    "label": label,
                }),
            })
            .collect(),
    )
}

/// Serialized [`OperationOutcome`] for the wire.
pub(crate) fn outcome_json(outcome: &OperationOutcome) -> Value {
    match outcome {
        OperationOutcome::Success { output } => {
            json!({ "status": "success", "output": output })
        }
        OperationOutcome::Conflicts {
            output,
            files,
            saved_changes_kept,
        } => json!({
            "status": "conflicts",
            "output": output,
            "files": files,
            "savedChangesKept": saved_changes_kept,
        }),
        OperationOutcome::LocalChanges {
            output,
            files,
            untracked,
        } => json!({
            "status": "localChanges",
            "output": output,
            "files": files,
            "untracked": untracked,
        }),
        OperationOutcome::Stopped { output } => {
            json!({ "status": "stopped", "output": output })
        }
        OperationOutcome::Error { output, error } => json!({
            "status": "error",
            "output": output,
            "message": error.message,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_payloads_cover_every_variant() {
        assert_eq!(
            outcome_json(&OperationOutcome::success())["status"],
            "success"
        );
        assert_eq!(
            outcome_json(&OperationOutcome::Conflicts {
                output: "CONFLICT".into(),
                files: vec!["a.rs".into()],
                saved_changes_kept: false,
            })["status"],
            "conflicts"
        );
        assert_eq!(
            outcome_json(&OperationOutcome::LocalChanges {
                output: String::new(),
                files: vec!["a.rs".into()],
                untracked: true,
            })["untracked"],
            true
        );
        assert_eq!(
            outcome_json(&OperationOutcome::Stopped {
                output: "Stopped at".into()
            })["status"],
            "stopped"
        );
    }

    /// `--root` comes from `rebaseRoot` / the dialog's `"root"` option; the
    /// `root` key stays the repository path and is never read as a boolean.
    #[test]
    fn rebase_root_flag_never_reads_the_repository_path() {
        let direct = json!({ "root": "/repo", "rebaseRoot": true });
        assert!(RebaseFlags::from_params(&direct).root);
        let dialog = json!({ "root": "/repo", "upstream": "", "options": ["root"] });
        assert!(RebaseFlags::from_params(&dialog).root);
        let plain = json!({ "root": "/repo", "upstream": "main" });
        assert!(!RebaseFlags::from_params(&plain).root);
        // A string `root` can never be coerced into `--root`.
        assert!(!RebaseFlags::from_params(&json!({ "root": "true" })).root);
        // The other dialog options are honoured as well.
        let flags = RebaseFlags::from_params(&json!({
            "root": "/repo",
            "options": ["interactive", "update-refs", "rebase-merges"],
        }));
        assert!(flags.interactive && flags.update_refs && flags.rebase_merges);
        assert!(!flags.root);
    }

    #[test]
    fn menu_payload_keeps_the_nested_shape() {
        let items = vec![
            MenuEntry::Item {
                label: "Commit…".into(),
                command: "ideagittool.commit".into(),
                icon: None,
                shortcut: Some("⌘K".into()),
                root: None,
            },
            MenuEntry::Separator { label: None },
        ];
        let value = menu_items_json(&items);
        assert_eq!(value[0]["command"], "ideagittool.commit");
        assert_eq!(value[1]["type"], "separator");
    }
}
