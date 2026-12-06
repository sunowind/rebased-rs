//! `ops` namespace: standalone Git operations (push / pull / fetch / Update
//! Project / merge / rebase / interactive rebase / reset / branches / tags /
//! worktrees / remotes / clone / init / ongoing-operation control).
//!
//! Operations that may stop with conflicts call
//! [`dialog::open_conflicts_if_any`] afterwards, so the iterative Conflicts
//! dialog pops up automatically (docs/CONTRACTS.md §6 flow).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rebased_core::exec::ExecOptions;
use rebased_core::ops::branches;
use rebased_core::ops::engine::{self, OperationOutcome, RunOptions, SmartPolicy, StashSaver};
use rebased_core::ops::history::{self, InteractiveRebaseOptions};
use rebased_core::ops::main_menu::{self, MenuContext, MenuEntry};
use rebased_core::ops::rebase_editor::{self, RebaseEntry};
use rebased_core::ops::remote::{self, FetchRemote, PullOptions, PushForce, PushSpec, PushTags};
use rebased_core::ops::update::{self, CleanWorkingTreePolicy, UpdateMethodChoice};
use rebased_core::ops::worktrees;
use rebased_types::ops::RebaseTodoItem;
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::dialog_host::{self, DialogMethods, DialogStep};
use crate::errors::{
    bool_field, invalid, parse_value, str_field, str_list_field, to_json, unknown_method,
};
use crate::events;
use crate::handlers::dialog;
use crate::handlers::{args_root, require_open_repo, require_repo, require_root};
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

// ---------------------------------------------------------------- dialogs (Wave 2, plan 02a)
//
// The webview owns every dialog UI (`web/src/dialog/dialogs/ops/*`); the
// host builds its props from the live repository state, opens it through
// [`dialog_host`] and runs the `rebased-core::ops` operation when the user
// submits. Nothing here re-implements a dialog or an operation.

/// Refreshes the repository caches and re-broadcasts the shell state after a
/// host-driven dialog ran an operation (repo list, Branches model, Commit
/// panel).
pub async fn after_dialog_operation(app: &AppHandle, state: &AppState, root: &str) {
    if let Some(repo) = state.repos.get(root) {
        let _ = repo.refresh().await;
    }
    crate::handlers::app::broadcast_repos(app, state);
    if let Ok(branches) = crate::handlers::branches::build_state(state).await {
        if let Ok(value) = serde_json::to_value(&branches) {
            events::emit_event(app, "branches", "state", value);
        }
    }
    let _ = crate::handlers::commit::broadcast_state(app, state).await;
}

/// `owner/branch` split of an upstream ref (`origin/feature/x` →
/// `("origin", "feature/x")`).
pub(crate) fn split_upstream(upstream: Option<&str>) -> (Option<String>, Option<String>) {
    match upstream.and_then(|name| name.split_once('/')) {
        Some((remote, branch)) if !remote.is_empty() && !branch.is_empty() => {
            (Some(remote.to_string()), Some(branch.to_string()))
        }
        _ => (None, None),
    }
}

/// Parses the NUL separated `git log` records of [`push_commits`].
fn parse_push_log(out: &str) -> Vec<Value> {
    out.split('\u{0}')
        .map(|record| record.trim_start_matches('\n'))
        .filter(|record| !record.is_empty())
        .filter_map(|record| {
            let mut parts = record.split('\u{1f}');
            let hash = parts.next()?.trim();
            if hash.is_empty() {
                return None;
            }
            Some(json!({
                "hash": hash,
                "subject": parts.next().unwrap_or_default(),
                "author": parts.next().unwrap_or_default(),
                "authorEmail": parts.next().unwrap_or_default(),
                "date": parts.next().unwrap_or("0").trim().parse::<i64>().unwrap_or(0),
            }))
        })
        .collect()
}

/// Branch names of `refs/remotes/<remote>` without the remote prefix.
async fn remote_branch_names(
    state: &AppState,
    root: &str,
    remote_name: &str,
) -> Result<Vec<String>, RpcError> {
    if remote_name.is_empty() {
        return Ok(Vec::new());
    }
    let prefix = format!("refs/remotes/{remote_name}/");
    let out = state
        .executor
        .run_with(
            Some(Path::new(root)),
            &["for-each-ref", "--format=%(refname)", &prefix],
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    let mut names: Vec<String> = out
        .stdout_utf8()
        .lines()
        .filter_map(|line| line.trim().strip_prefix(prefix.as_str()))
        .filter(|name| !name.is_empty() && *name != "HEAD")
        .map(str::to_string)
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

/// Commits of `source` that the remote branch lacks, plus whether the target
/// branch does not exist on the remote yet.
async fn push_commits(
    state: &AppState,
    root: &str,
    remote_name: &str,
    target: &str,
    source: &str,
) -> Result<(Vec<Value>, bool), RpcError> {
    if remote_name.is_empty() || target.is_empty() || source.is_empty() {
        return Ok((Vec::new(), false));
    }
    validate_git_arg(remote_name, "The remote name")?;
    validate_git_arg(target, "The target branch")?;
    validate_git_arg(source, "The source ref")?;
    let branches = remote_branch_names(state, root, remote_name).await?;
    let is_new = !branches.iter().any(|branch| branch == target);
    let range = if is_new {
        source.to_string()
    } else {
        format!("refs/remotes/{remote_name}/{target}..{source}")
    };
    let out = state
        .executor
        .run_with(
            Some(Path::new(root)),
            &[
                "log",
                "-n",
                "500",
                "--format=%H%x1f%s%x1f%an%x1f%ae%x1f%ct%x00",
                &range,
                "--",
            ],
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    let commits = if out.exit_code == 0 {
        parse_push_log(&out.stdout_utf8())
    } else {
        Vec::new()
    };
    Ok((commits, is_new))
}

/// Human readable failure of a push (stderr first, then stdout).
fn push_error_message(outcome: &remote::PushOutcome) -> String {
    outcome
        .error
        .as_ref()
        .map(|error| error.message.trim().to_string())
        .filter(|message| !message.is_empty())
        .or_else(|| {
            let output = outcome.output.trim();
            (!output.is_empty()).then(|| output.to_string())
        })
        .unwrap_or_else(|| "Push failed".to_string())
}

/// Human readable failure of an [`OperationOutcome`].
fn outcome_error_message(outcome: &OperationOutcome) -> String {
    match outcome {
        OperationOutcome::Error { output, error } => {
            if error.message.trim().is_empty() {
                output.trim().to_string()
            } else {
                error.message.clone()
            }
        }
        OperationOutcome::Conflicts { .. } => "The operation stopped with conflicts".to_string(),
        OperationOutcome::LocalChanges { .. } => {
            "Local changes would be overwritten".to_string()
        }
        other => crate::handlers::ops::outcome_json(other)["output"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_string(),
    }
}

/// Rejects a user supplied git argument that could be read as an option
/// (`-h`) or smuggle whitespace / control characters into the command line.
fn validate_git_arg(value: &str, context: &str) -> Result<(), RpcError> {
    if value.trim().is_empty() {
        return Err(invalid(format!("{context} cannot be empty")));
    }
    if value.starts_with('-') || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid(format!(
            "{context} {value:?} is not a valid revision or name"
        )));
    }
    Ok(())
}

/// Rejects a dialog `submit` when the operation failed (the webview keeps the
/// dialog open and shows the message); conflicts are a normal outcome.
fn require_outcome_ok(outcome: &OperationOutcome) -> Result<(), RpcError> {
    match outcome {
        OperationOutcome::Error { .. } | OperationOutcome::LocalChanges { .. } => {
            Err(invalid(outcome_error_message(outcome)))
        }
        _ => Ok(()),
    }
}

/// Surfaces a failed operation of a dialog without an inline error strip
/// (`ops.reset` / `ops.update`) as a toast.
fn toast_outcome_error(app: &AppHandle, title: &str, outcome: &OperationOutcome) {
    if matches!(outcome, OperationOutcome::Error { .. }) {
        events::emit_error_toast(app, title, outcome_error_message(outcome));
    }
}

/// `ops.push` dialog props (`web/src/dialog/dialogs/ops/push.tsx`).
pub async fn push_dialog_props(
    state: &AppState,
    root: &str,
    info: &rebased_types::RepoInfo,
) -> Result<Value, RpcError> {
    let remotes = remote::list_remotes(&state.executor, Path::new(root)).await?;
    let names: Vec<String> = remotes.iter().map(|r| r.name.clone()).collect();
    let mut remote_branches = serde_json::Map::new();
    for name in &names {
        remote_branches.insert(
            name.clone(),
            json!(remote_branch_names(state, root, name).await?),
        );
    }
    let (upstream_remote, upstream_branch) = split_upstream(info.upstream.as_deref());
    let remote_name = upstream_remote
        .filter(|name| names.contains(name))
        .or_else(|| remote::default_remote(&remotes))
        .unwrap_or_default();
    let target = upstream_branch
        .or_else(|| info.branch.clone())
        .unwrap_or_default();
    let problem = if info.empty {
        Some("The repository has no commits")
    } else if info.branch.is_none() {
        Some("Checkout a branch to push")
    } else if remote_name.is_empty() {
        Some("The repository has no remote")
    } else {
        None
    };
    let (commits, is_new) = match problem {
        Some(_) => (Vec::new(), false),
        None => {
            push_commits(
                state,
                root,
                &remote_name,
                &target,
                info.branch.as_deref().unwrap_or("HEAD"),
            )
            .await?
        }
    };
    Ok(json!({
        "title": format!("Push — {}", info.name),
        "repos": [{
            "root": root,
            "name": info.name,
            "source": info.branch.clone().unwrap_or_else(|| "HEAD".to_string()),
            "remote": remote_name,
            "target": target,
            "remotes": names,
            "remoteBranches": remote_branches,
            "commits": commits,
            "isNew": is_new,
            "hasUpstream": info.upstream.is_some(),
            "checked": true,
            "problem": problem,
        }],
        "tagsMode": "none",
        "runHooks": true,
        "forceAllowed": info.branch.is_some(),
    }))
}

/// Pushes `spec`, and on a rejected (non-fast-forward) push asks
/// `ops.pushRejected` whether to merge / rebase the remote branch in and
/// retry once.
pub(crate) async fn push_with_recovery(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    spec: &PushSpec,
) -> Result<remote::PushOutcome, RpcError> {
    let first =
        remote::push(&state.executor, Path::new(root), spec, &RunOptions::default()).await?;
    if first.is_ok() {
        after_dialog_operation(app, state, root).await;
        return Ok(first);
    }
    let current_branch = state.repos.get(root).and_then(|repo| repo.info().branch);
    if !first.needs_update || current_branch.as_deref() != Some(spec.source.as_str()) {
        return Err(invalid(push_error_message(&first)));
    }
    let range = format!(
        "refs/remotes/{}/{}..{}",
        spec.remote, spec.target, spec.source
    );
    let has_merges = state
        .executor
        .run_with(
            Some(Path::new(root)),
            &["rev-list", "--merges", "--count", &range],
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await
        .ok()
        .and_then(|out| out.stdout_utf8().trim().parse::<u32>().ok())
        .map(|count| count > 0)
        .unwrap_or(false);
    let props = json!({ "branch": spec.source, "hasMerges": has_merges });
    let choice =
        dialog_host::show_dialog(app, &state.dialogs, "ops.pushRejected", props, None).await?;
    let Some(button) = choice.and_then(|value| str_field(&value, "button")) else {
        return Err(invalid(push_error_message(&first)));
    };
    let options = PullOptions {
        rebase: button == "rebase",
        autostash: true,
        ..Default::default()
    };
    let pulled = remote::pull(
        &state.executor,
        Path::new(root),
        &spec.remote,
        &spec.target,
        &options,
        &RunOptions::default(),
    )
    .await?;
    dialog::open_conflicts_if_any(app, state, root).await?;
    if !pulled.outcome.is_success() {
        return Err(invalid(outcome_error_message(&pulled.outcome)));
    }
    let retry =
        remote::push(&state.executor, Path::new(root), spec, &RunOptions::default()).await?;
    after_dialog_operation(app, state, root).await;
    if !retry.is_ok() {
        return Err(invalid(push_error_message(&retry)));
    }
    Ok(retry)
}

/// Runs the submitted `ops.push` payload.
async fn push_submit(
    app: &AppHandle,
    state: &AppState,
    payload: &Value,
) -> Result<Value, RpcError> {
    let entries: Vec<Value> = payload
        .get("repos")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if entries.is_empty() {
        return Err(invalid("ops.push: select a repository to push"));
    }
    let force = match str_field(payload, "force").as_deref() {
        Some("force") => Some(PushForce::Force),
        Some("lease") => Some(PushForce::Lease),
        _ => None,
    };
    let tags = match str_field(payload, "tags").as_deref() {
        Some("all") => Some(PushTags::All),
        Some("current") => Some(PushTags::Current),
        _ => None,
    };
    let run_hooks = payload
        .get("runHooks")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut results = Vec::new();
    for entry in entries {
        let root = require_open_repo(state, &str_field(&entry, "root").unwrap_or_default())?;
        let remote_name = str_field(&entry, "remote")
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| invalid("ops.push: select a remote"))?;
        let source = str_field(&entry, "source")
            .filter(|source| !source.trim().is_empty())
            .ok_or_else(|| invalid("ops.push: select a branch to push"))?;
        let target = str_field(&entry, "target")
            .filter(|target| !target.trim().is_empty())
            .unwrap_or_else(|| source.clone());
        validate_git_arg(&remote_name, "The remote")?;
        validate_git_arg(&source, "The source branch")?;
        validate_git_arg(&target, "The target branch")?;
        let spec = PushSpec {
            remote: remote_name,
            source: source.clone(),
            target,
            force,
            tags,
            no_verify: !run_hooks,
            set_upstream: bool_field(&entry, "setUpstream"),
        };
        let outcome = push_with_recovery(app, state, &root, &spec).await?;
        results.push(json!({
            "root": root,
            "source": source,
            "ok": outcome.is_ok(),
            "status": format!("{:?}", outcome.status),
            "output": outcome.output,
        }));
    }
    Ok(json!({ "results": results }))
}

/// Opens `ops.push` (`web/src/dialog/dialogs/ops/push.tsx`): the per-repo
/// target, the commits to push and its `commits` / `commitChanges` /
/// `showDiff` scoped RPC.
pub async fn open_push_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
) -> Result<Option<Value>, RpcError> {
    let (root, repo) = require_repo(state, Some(root.to_string()))?;
    let props = push_dialog_props(state, &root, &repo.info()).await?;
    let app_handle = app.clone();
    let root_owned = root.clone();
    let methods: DialogMethods = Arc::new(move |_id, method, payload| {
        let app = app_handle.clone();
        let root = root_owned.clone();
        Box::pin(async move {
            let state = app.state::<AppState>();
            match method.as_str() {
                "commits" => {
                    let repo_root = require_open_repo(
                        &state,
                        &str_field(&payload, "root").unwrap_or(root),
                    )?;
                    let remote_name = str_field(&payload, "remote").unwrap_or_default();
                    let target = str_field(&payload, "target").unwrap_or_default();
                    let source = str_field(&payload, "source").unwrap_or_default();
                    let (commits, is_new) =
                        push_commits(&state, &repo_root, &remote_name, &target, &source).await?;
                    Ok(DialogStep::Reply(json!({ "commits": commits, "isNew": is_new })))
                }
                "commitChanges" => {
                    let repo_root = require_open_repo(
                        &state,
                        &str_field(&payload, "root").unwrap_or(root),
                    )?;
                    let hashes = str_list_field(&payload, "hashes");
                    let mut changes: Vec<Value> = Vec::new();
                    if let Some(newest) = hashes.first() {
                        let (loaded, _, _) = rebased_core::log::load_changes(
                            &state.executor,
                            Path::new(&repo_root),
                            &hashes,
                            |_| None,
                        )
                        .await?;
                        for change in &loaded {
                            if let Ok(mut value) = serde_json::to_value(change) {
                                if let Value::Object(map) = &mut value {
                                    map.insert(
                                        "hash".to_string(),
                                        Value::String(newest.clone()),
                                    );
                                }
                                changes.push(value);
                            }
                        }
                    }
                    Ok(DialogStep::Reply(json!(changes)))
                }
                "showDiff" => {
                    let change = payload.get("change").cloned().unwrap_or(Value::Null);
                    let hash = str_field(&payload, "hash").unwrap_or_default();
                    let repo_root = require_open_repo(
                        &state,
                        &str_field(&change, "root").unwrap_or(root),
                    )?;
                    let path = str_field(&change, "path")
                        .ok_or_else(|| invalid("showDiff requires a path"))?;
                    crate::handlers::validate_repo_relative_path(&repo_root, &path)?;
                    if !hash.is_empty() {
                        validate_git_arg(&hash, "The commit hash")?;
                        let mut request = crate::windows::DiffWindowRequest::diff(
                            &repo_root,
                            &path,
                            &format!("{hash}^"),
                            &hash,
                        );
                        if let Some(old_path) = str_field(&change, "oldPath") {
                            crate::handlers::validate_repo_relative_path(&repo_root, &old_path)?;
                            request.old_path = Some(old_path);
                        }
                        crate::windows::open_diff_window(&app, &request)?;
                    }
                    Ok(DialogStep::Reply(Value::Null))
                }
                "submit" => {
                    let value = push_submit(&app, &state, &payload).await?;
                    Ok(DialogStep::Resolve(value))
                }
                _ => Ok(DialogStep::KeepOpen),
            }
        })
    });
    dialog_host::show_dialog(app, &state.dialogs, "ops.push", props, Some(methods)).await
}

/// Opens `ops.update` (`Git > Update Project…` / the toolbar `Update`):
/// merge or rebase the incoming changes, optionally reset to the remote
/// branch.
pub async fn open_update_project_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
) -> Result<Option<Value>, RpcError> {
    let (root, repo) = require_repo(state, Some(root.to_string()))?;
    let info = repo.info();
    let names = vec![info.name.clone()];
    let can_reset = info.upstream.is_some() && !info.empty;
    let props = json!({
        "method": "merge",
        "saveChanges": "stash",
        "repos": names,
        "canReset": can_reset,
    });
    let app_handle = app.clone();
    let root_owned = root.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let root = root_owned.clone();
        async move {
            let state = app.state::<AppState>();
            let root = require_open_repo(&state, &root)?;
            let value = if str_field(&payload, "button").as_deref() == Some("reset") {
                let result = update::reset_to_remote_branch(
                    &state.executor,
                    Path::new(&root),
                    bool_field(&payload, "force"),
                )
                .await?;
                dialog::open_conflicts_if_any(&app, &state, &root).await?;
                json!({
                    "outcome": update_outcome_json(&result.outcome),
                    "before": result.before,
                    "after": result.after,
                })
            } else {
                let choice = match str_field(&payload, "method").as_deref() {
                    Some("rebase") => UpdateMethodChoice::Rebase,
                    _ => UpdateMethodChoice::Merge,
                };
                let policy = match str_field(&payload, "saveChanges").as_deref() {
                    Some("shelve") => CleanWorkingTreePolicy::Shelve,
                    _ => CleanWorkingTreePolicy::Stash,
                };
                let results = update::update_project(
                    &state.executor,
                    &[PathBuf::from(&root)],
                    choice,
                    policy,
                    None,
                )
                .await?;
                for result in &results {
                    dialog::open_conflicts_if_any(&app, &state, &result.root).await?;
                    match &result.result.outcome {
                        update::UpdateOutcome::Skipped { reason } => {
                            events::emit_error_toast(&app, "Update Project", reason.clone());
                        }
                        update::UpdateOutcome::Operation(outcome) => {
                            toast_outcome_error(&app, "Update Project", outcome);
                        }
                    }
                }
                json!({
                    "results": results.iter().map(|r| json!({
                        "root": r.root,
                        "commits": r.result.commits,
                        "files": r.result.files,
                        "outcome": update_outcome_json(&r.result.outcome),
                    })).collect::<Vec<_>>(),
                })
            };
            after_dialog_operation(&app, &state, &root).await;
            Ok(value)
        }
    });
    dialog_host::show_dialog(app, &state.dialogs, "ops.update", props, Some(methods)).await
}

/// Opens `ops.reset` (`Git > Reset HEAD…`, the log's
/// `Reset Current Branch to Here…`).
pub async fn open_reset_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    commits: Vec<Value>,
    mode: Option<String>,
    editable: bool,
) -> Result<Option<Value>, RpcError> {
    let (root, repo) = require_repo(state, Some(root.to_string()))?;
    let info = repo.info();
    let props = json!({
        "commits": commits,
        "branch": info.branch.unwrap_or_else(|| "HEAD".to_string()),
        "mode": mode,
        "editable": editable,
    });
    let app_handle = app.clone();
    let root_owned = root.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let root = root_owned.clone();
        async move {
            let state = app.state::<AppState>();
            let root = require_open_repo(&state, &root)?;
            let mode = match str_field(&payload, "mode").as_deref() {
                Some("soft") => history::ResetMode::Soft,
                Some("hard") => history::ResetMode::Hard,
                Some("keep") => history::ResetMode::Keep,
                _ => history::ResetMode::Mixed,
            };
            let target = str_field(&payload, "target")
                .map(|target| target.trim().to_string())
                .filter(|target| !target.is_empty())
                .ok_or_else(|| invalid("ops.reset: select a commit to reset to"))?;
            validate_git_arg(&target, "The reset target")?;
            let outcome =
                history::reset_head(&state.executor, Path::new(&root), mode, &target).await?;
            dialog::open_conflicts_if_any(&app, &state, &root).await?;
            toast_outcome_error(&app, "Reset HEAD", &outcome);
            after_dialog_operation(&app, &state, &root).await;
            Ok(outcome_json(&outcome))
        }
    });
    dialog_host::show_dialog(app, &state.dialogs, "ops.reset", props, Some(methods)).await
}

/// Commit summaries for the `ops.reset` / `ops.notFullyMerged` lists.
pub async fn commit_summaries(
    state: &AppState,
    root: &str,
    hashes: &[String],
) -> Result<Vec<Value>, RpcError> {
    if hashes.is_empty() {
        return Ok(Vec::new());
    }
    let repo_name = state
        .repos
        .get(root)
        .map(|repo| repo.name().to_string())
        .unwrap_or_default();
    let mut args: Vec<&str> = vec![
        "log",
        "--no-walk=unsorted",
        "--format=%H%x1f%s%x1f%an%x1f%ae%x1f%ct%x00",
    ];
    for hash in hashes {
        validate_git_arg(hash, "The commit hash")?;
    }
    args.extend(hashes.iter().map(String::as_str));
    args.push("--");
    let out = state
        .executor
        .run_with(
            Some(Path::new(root)),
            &args,
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    let mut commits = parse_push_log(&out.stdout_utf8());
    for commit in &mut commits {
        if let Value::Object(map) = commit {
            map.insert("repo".to_string(), Value::String(repo_name.clone()));
        }
    }
    Ok(commits)
}

/// Opens `ops.checkoutRevision` (`Git > Checkout Tag or Revision…`, the
/// Branches popup action and the log's `Checkout Revision…`).
pub async fn open_checkout_revision_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
) -> Result<Option<Value>, RpcError> {
    let (root, repo) = require_repo(state, Some(root.to_string()))?;
    let mut items: Vec<Value> = repo
        .refs()
        .iter()
        .filter(|reference| {
            matches!(
                reference.ref_type,
                rebased_types::RefType::Local
                    | rebased_types::RefType::Remote
                    | rebased_types::RefType::Tag
            )
        })
        .map(|reference| {
            let icon = if reference.ref_type == rebased_types::RefType::Tag {
                "nodes/tag"
            } else {
                "general/vcs"
            };
            json!({ "value": reference.name, "icon": icon })
        })
        .collect();
    items.sort_by(|a, b| a["value"].as_str().cmp(&b["value"].as_str()));
    let props = json!({ "refs": items });
    let app_handle = app.clone();
    let root_owned = root.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let root = root_owned.clone();
        async move {
            let state = app.state::<AppState>();
            let root = require_open_repo(&state, &root)?;
            let revision = str_field(&payload, "ref")
                .map(|revision| revision.trim().to_string())
                .filter(|revision| !revision.is_empty())
                .ok_or_else(|| invalid("ops.checkoutRevision: enter a revision"))?;
            validate_git_arg(&revision, "The revision")?;
            let mut saver = StashSaver::new(true);
            let mut outcome = branches::checkout_tag_or_revision(
                &state.executor,
                Path::new(&root),
                &revision,
                SmartPolicy::Fail,
                &mut saver,
            )
            .await?
            .ok_or_else(|| invalid(format!("ops.checkoutRevision: unknown revision {revision}")))?;
            if matches!(outcome, OperationOutcome::LocalChanges { .. }) {
                match ask_smart_operation(&app, &state, &root, "checkout", &outcome).await? {
                    Some(policy) => {
                        let mut saver = StashSaver::new(true);
                        if let Some(result) = branches::checkout_tag_or_revision(
                            &state.executor,
                            Path::new(&root),
                            &revision,
                            policy,
                            &mut saver,
                        )
                        .await?
                        {
                            outcome = result;
                        }
                    }
                    None => return Ok(json!({ "status": "cancelled" })),
                }
            }
            require_outcome_ok(&outcome)?;
            dialog::open_conflicts_if_any(&app, &state, &root).await?;
            after_dialog_operation(&app, &state, &root).await;
            Ok(outcome_json(&outcome))
        }
    });
    dialog_host::show_dialog(
        app,
        &state.dialogs,
        "ops.checkoutRevision",
        props,
        Some(methods),
    )
    .await
}

/// Opens `ops.smartOperation` (`Git Checkout Problem`): stash / force /
/// cancel when local changes block an operation. `None` = cancelled.
pub async fn ask_smart_operation(
    app: &AppHandle,
    state: &AppState,
    _root: &str,
    operation: &str,
    outcome: &OperationOutcome,
) -> Result<Option<SmartPolicy>, RpcError> {
    let OperationOutcome::LocalChanges {
        files, untracked, ..
    } = outcome
    else {
        return Ok(None);
    };
    let props = json!({
        "operation": operation,
        "files": files,
        "untracked": untracked,
    });
    let value =
        dialog_host::show_dialog(app, &state.dialogs, "ops.smartOperation", props, None).await?;
    Ok(match value.and_then(|value| str_field(&value, "button")).as_deref() {
        Some("smart") => Some(SmartPolicy::Smart),
        Some("force") => Some(SmartPolicy::Force),
        _ => None,
    })
}

/// Opens `ops.notFullyMerged`: `true` = force delete the branch.
pub async fn confirm_force_delete_branch(
    app: &AppHandle,
    state: &AppState,
    _root: &str,
    name: &str,
    base: &str,
    commits: &[engine::UnmergedCommit],
) -> Result<bool, RpcError> {
    let props = json!({
        "branch": name,
        "base": base,
        "commits": commits.iter().map(|commit| json!({
            "hash": commit.hash,
            "subject": commit.subject,
            "author": commit.author,
            "date": commit.date,
        })).collect::<Vec<_>>(),
    });
    let value =
        dialog_host::show_dialog(app, &state.dialogs, "ops.notFullyMerged", props, None).await?;
    Ok(value
        .and_then(|value| str_field(&value, "button"))
        .as_deref()
        == Some("delete"))
}

/// Remote name rules of `Git > Manage Remotes…` (mirrors the webview form).
pub(crate) fn validate_remote(name: &str, url: &str) -> Result<(), RpcError> {
    let trimmed_name = name.trim();
    let trimmed_url = url.trim();
    if trimmed_name.is_empty() {
        return Err(invalid("Remote name cannot be empty"));
    }
    if trimmed_url.is_empty() {
        return Err(invalid("Remote URL cannot be empty"));
    }
    if trimmed_name.starts_with('-')
        || trimmed_name
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c))
    {
        return Err(invalid("Remote name contains illegal characters"));
    }
    if trimmed_url.starts_with('-') || trimmed_url.chars().any(char::is_control) {
        return Err(invalid("Remote URL contains illegal characters"));
    }
    Ok(())
}

/// Rows of the `ops.remotes` dialog (all open repositories).
async fn remote_rows(state: &AppState) -> Result<Vec<Value>, RpcError> {
    let mut rows = Vec::new();
    for repo in state.repos.repositories() {
        let root = repo.root().to_string_lossy().into_owned();
        let name = repo.name().to_string();
        for reference in remote::list_remotes(&state.executor, repo.root()).await? {
            rows.push(json!({
                "root": root,
                "repo": name,
                "name": reference.name,
                "url": reference.push_url,
            }));
        }
    }
    Ok(rows)
}

/// Opens `ops.remotes` (`Git > Manage Remotes…`): add / edit / remove the
/// remotes of every open repository (`addRemote` / `editRemote` /
/// `removeRemote` scoped RPC).
pub async fn open_remotes_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
) -> Result<Option<Value>, RpcError> {
    let _ = require_repo(state, Some(root.to_string()))?;
    let repos: Vec<Value> = state
        .repos
        .repositories()
        .iter()
        .map(|repo| {
            json!({
                "root": repo.root().to_string_lossy(),
                "name": repo.name(),
            })
        })
        .collect();
    let props = json!({ "remotes": remote_rows(state).await?, "repos": repos });
    let app_handle = app.clone();
    let methods: DialogMethods = Arc::new(move |_id, method, payload| {
        let app = app_handle.clone();
        Box::pin(async move {
            let state = app.state::<AppState>();
            let repo_root = match method.as_str() {
                "submit" => return Ok(DialogStep::Resolve(Value::Null)),
                "addRemote" => {
                    let repo_root = require_open_repo(
                        &state,
                        &str_field(&payload, "root").unwrap_or_default(),
                    )?;
                    let name = str_field(&payload, "name").unwrap_or_default();
                    let url = str_field(&payload, "url").unwrap_or_default();
                    validate_remote(&name, &url)?;
                    remote::add_remote(
                        &state.executor,
                        Path::new(&repo_root),
                        name.trim(),
                        url.trim(),
                    )
                    .await?;
                    repo_root
                }
                "editRemote" => {
                    let repo_root = require_open_repo(
                        &state,
                        &str_field(&payload, "root").unwrap_or_default(),
                    )?;
                    let name = str_field(&payload, "name").unwrap_or_default();
                    let url = str_field(&payload, "url").unwrap_or_default();
                    let old_name = str_field(&payload, "oldName")
                        .filter(|old| !old.trim().is_empty())
                        .unwrap_or_else(|| name.trim().to_string());
                    validate_remote(&name, &url)?;
                    validate_remote(&old_name, &url)?;
                    remote::edit_remote(
                        &state.executor,
                        Path::new(&repo_root),
                        old_name.trim(),
                        name.trim(),
                        url.trim(),
                    )
                    .await?;
                    repo_root
                }
                "removeRemote" => {
                    let repo_root = require_open_repo(
                        &state,
                        &str_field(&payload, "root").unwrap_or_default(),
                    )?;
                    let name = str_field(&payload, "name")
                        .ok_or_else(|| invalid("removeRemote requires a name"))?;
                    validate_git_arg(name.trim(), "The remote name")?;
                    remote::remove_remote(&state.executor, Path::new(&repo_root), name.trim())
                        .await?;
                    repo_root
                }
                _ => return Ok(DialogStep::KeepOpen),
            };
            after_dialog_operation(&app, &state, &repo_root).await;
            Ok(DialogStep::Reply(json!(remote_rows(&state).await?)))
        })
    });
    dialog_host::show_dialog(app, &state.dialogs, "ops.remotes", props, Some(methods)).await
}

/// `ComboItem` list of the branches / refs of a single repository.
fn branch_items(
    repo: &rebased_core::repo::Repository,
    kinds: &[rebased_types::RefType],
    exclude: Option<&str>,
) -> Vec<Value> {
    let mut items: Vec<Value> = Vec::new();
    for reference in repo.refs() {
        if !kinds.contains(&reference.ref_type) {
            continue;
        }
        if exclude == Some(reference.name.as_str()) {
            continue;
        }
        let icon = if reference.ref_type == rebased_types::RefType::Tag {
            "nodes/tag"
        } else {
            "general/vcs"
        };
        items.push(json!({ "value": reference.name, "icon": icon }));
    }
    items.sort_by(|a, b| a["value"].as_str().cmp(&b["value"].as_str()));
    items.dedup_by(|a, b| a["value"] == b["value"]);
    items
}

/// Opens `ops.merge` (`Git > Merge…`).
pub async fn open_merge_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    initial_branch: Option<String>,
) -> Result<Option<Value>, RpcError> {
    let (root, repo) = require_repo(state, Some(root.to_string()))?;
    let info = repo.info();
    let current = info.branch.clone();
    let items = branch_items(
        &repo,
        &[rebased_types::RefType::Local, rebased_types::RefType::Remote],
        current.as_deref(),
    );
    let mut branches = serde_json::Map::new();
    branches.insert(root.clone(), json!(items));
    let props = json!({
        "repos": [{ "root": root, "name": info.name, "branch": info.branch.unwrap_or_default() }],
        "root": root,
        "branches": branches,
        "initialBranch": initial_branch,
    });
    let app_handle = app.clone();
    let root_owned = root.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let root = root_owned.clone();
        async move {
            let state = app.state::<AppState>();
            let repo_root = require_open_repo(
                &state,
                &str_field(&payload, "root").unwrap_or(root),
            )?;
            let branch = str_field(&payload, "branch")
                .map(|branch| branch.trim().to_string())
                .filter(|branch| !branch.is_empty())
                .ok_or_else(|| invalid("The merge branch should be selected."))?;
            validate_git_arg(&branch, "The merge branch")?;
            let flags = str_list_field(&payload, "options");
            for unsupported in ["ff-only", "allow-unrelated-histories", "no-verify"] {
                if flags.iter().any(|flag| flag == unsupported) {
                    return Err(invalid(format!(
                        "ops.merge: --{unsupported} is not supported yet"
                    )));
                }
            }
            let message = str_field(&payload, "message")
                .map(|message| message.trim().to_string())
                .filter(|message| !message.is_empty());
            let options = |policy: SmartPolicy| history::MergeBranchOptions {
                message: message.clone(),
                no_commit: flags.iter().any(|flag| flag == "no-commit"),
                squash: flags.iter().any(|flag| flag == "squash"),
                no_ff: flags.iter().any(|flag| flag == "no-ff"),
                smart_policy: policy,
            };
            let mut saver = StashSaver::new(true);
            let mut outcome = history::merge_branch(
                &state.executor,
                Path::new(&repo_root),
                &branch,
                &options(SmartPolicy::Fail),
                &mut saver,
            )
            .await?;
            if matches!(outcome, OperationOutcome::LocalChanges { .. }) {
                match ask_smart_operation(&app, &state, &repo_root, "merge", &outcome).await? {
                    Some(policy) => {
                        let mut saver = StashSaver::new(true);
                        outcome = history::merge_branch(
                            &state.executor,
                            Path::new(&repo_root),
                            &branch,
                            &options(policy),
                            &mut saver,
                        )
                        .await?;
                    }
                    None => return Ok(json!({ "status": "cancelled" })),
                }
            }
            require_outcome_ok(&outcome)?;
            dialog::open_conflicts_if_any(&app, &state, &repo_root).await?;
            after_dialog_operation(&app, &state, &repo_root).await;
            Ok(outcome_json(&outcome))
        }
    });
    dialog_host::show_dialog(app, &state.dialogs, "ops.merge", props, Some(methods)).await
}

/// Opens `ops.pull` (`Git > Pull…`).
pub async fn open_pull_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
) -> Result<Option<Value>, RpcError> {
    let (root, repo) = require_repo(state, Some(root.to_string()))?;
    let info = repo.info();
    let remotes = remote::list_remotes(&state.executor, Path::new(&root)).await?;
    let names: Vec<String> = remotes.iter().map(|r| r.name.clone()).collect();
    let default_remote = remote::default_remote(&remotes).unwrap_or_default();
    let (upstream_remote, upstream_branch) = split_upstream(info.upstream.as_deref());
    let mut remote_branches = serde_json::Map::new();
    for name in &names {
        remote_branches.insert(
            name.clone(),
            json!(remote_branch_names(state, &root, name).await?),
        );
    }
    let mut remotes_map = serde_json::Map::new();
    remotes_map.insert(root.clone(), json!(names));
    let mut branch_map = serde_json::Map::new();
    branch_map.insert(root.clone(), Value::Object(remote_branches));
    let default_branch = upstream_branch
        .or_else(|| info.branch.clone())
        .unwrap_or_default();
    let mut default_remote_map = serde_json::Map::new();
    default_remote_map.insert(
        root.clone(),
        json!(upstream_remote
            .filter(|name| names.contains(name))
            .unwrap_or(default_remote)),
    );
    let mut default_branch_map = serde_json::Map::new();
    default_branch_map.insert(root.clone(), json!(default_branch));
    let props = json!({
        "repos": [{ "root": root, "name": info.name, "branch": info.branch.unwrap_or_default() }],
        "root": root,
        "remotes": remotes_map,
        "remoteBranches": branch_map,
        "defaultRemote": default_remote_map,
        "defaultBranch": default_branch_map,
        "options": [],
    });
    let app_handle = app.clone();
    let root_owned = root.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let root = root_owned.clone();
        async move {
            let state = app.state::<AppState>();
            let repo_root = require_open_repo(
                &state,
                &str_field(&payload, "root").unwrap_or(root),
            )?;
            let remote_name = str_field(&payload, "remote")
                .filter(|name| !name.trim().is_empty())
                .ok_or_else(|| invalid("Select a remote to pull from"))?;
            let branch = str_field(&payload, "branch")
                .map(|branch| branch.trim().to_string())
                .filter(|branch| !branch.is_empty())
                .ok_or_else(|| invalid("Select a branch to pull"))?;
            validate_git_arg(&remote_name, "The remote")?;
            validate_git_arg(&branch, "The pulled branch")?;
            let flags = str_list_field(&payload, "options");
            for unsupported in ["no-ff", "squash", "no-commit", "no-verify"] {
                if flags.iter().any(|flag| flag == unsupported) {
                    return Err(invalid(format!(
                        "ops.pull: --{unsupported} is not supported yet"
                    )));
                }
            }
            let options = PullOptions {
                rebase: flags.iter().any(|flag| flag == "rebase"),
                ff_only: flags.iter().any(|flag| flag == "ff-only"),
                autostash: true,
            };
            let result = remote::pull(
                &state.executor,
                Path::new(&repo_root),
                &remote_name,
                &branch,
                &options,
                &RunOptions::default(),
            )
            .await?;
            require_outcome_ok(&result.outcome)?;
            dialog::open_conflicts_if_any(&app, &state, &repo_root).await?;
            after_dialog_operation(&app, &state, &repo_root).await;
            Ok(json!({
                "outcome": outcome_json(&result.outcome),
                "before": result.before,
                "after": result.after,
                "commits": result.commits,
                "files": result.files,
            }))
        }
    });
    dialog_host::show_dialog(app, &state.dialogs, "ops.pull", props, Some(methods)).await
}

/// Opens `ops.rebase` (`Git > Rebase…`).
pub async fn open_rebase_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
) -> Result<Option<Value>, RpcError> {
    let (root, repo) = require_repo(state, Some(root.to_string()))?;
    let info = repo.info();
    let refs = branch_items(
        &repo,
        &[
            rebased_types::RefType::Local,
            rebased_types::RefType::Remote,
            rebased_types::RefType::Tag,
        ],
        None,
    );
    let locals = branch_items(&repo, &[rebased_types::RefType::Local], None);
    let mut refs_map = serde_json::Map::new();
    refs_map.insert(root.clone(), json!(refs));
    let mut locals_map = serde_json::Map::new();
    locals_map.insert(root.clone(), json!(locals));
    let props = json!({
        "repos": [{ "root": root, "name": info.name, "branch": info.branch.unwrap_or_default() }],
        "root": root,
        "refs": refs_map,
        "locals": locals_map,
        "initialUpstream": null,
        "initialOptions": [],
    });
    let app_handle = app.clone();
    let root_owned = root.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let root = root_owned.clone();
        async move {
            let state = app.state::<AppState>();
            let repo_root = require_open_repo(
                &state,
                &str_field(&payload, "root").unwrap_or(root),
            )?;
            let flags = str_list_field(&payload, "options");
            if flags.iter().any(|flag| flag == "keep-empty") {
                return Err(invalid("ops.rebase: --keep-empty is not supported yet"));
            }
            let upstream = str_field(&payload, "upstream")
                .map(|upstream| upstream.trim().to_string())
                .filter(|upstream| !upstream.is_empty());
            if let Some(upstream_ref) = &upstream {
                validate_git_arg(upstream_ref, "The rebase upstream")?;
            }
            if flags.iter().any(|flag| flag == "interactive") {
                crate::handlers::log::open_interactive_rebase_dialog(
                    &app,
                    &state,
                    &repo_root,
                    upstream.as_deref(),
                )
                .await?;
                return Ok(Value::Null);
            }
            let root_flag = flags.iter().any(|flag| flag == "root");
            let upstream = match upstream {
                Some(upstream) => upstream,
                None if root_flag => "HEAD".to_string(),
                None => return Err(invalid("ops.rebase: select a branch or hash to rebase onto")),
            };
            let switch = flags.iter().any(|flag| flag == "switch");
            let switch_branch = if switch {
                str_field(&payload, "branch")
                    .map(|branch| branch.trim().to_string())
                    .filter(|branch| !branch.is_empty())
            } else {
                None
            };
            if switch && switch_branch.is_none() {
                return Err(invalid("Select a branch to switch to"));
            }
            let onto = str_field(&payload, "onto")
                .map(|onto| onto.trim().to_string())
                .filter(|onto| !onto.is_empty());
            if !root_flag {
                validate_git_arg(&upstream, "The rebase upstream")?;
            }
            if let Some(onto) = &onto {
                validate_git_arg(onto, "The new base")?;
            }
            if let Some(branch) = &switch_branch {
                validate_git_arg(branch, "The branch to rebase")?;
            }
            let rebase_options = history::RebaseBranchOptions {
                onto,
                switch_branch,
                interactive: false,
                update_refs: flags.iter().any(|flag| flag == "update-refs"),
                rebase_merges: flags.iter().any(|flag| flag == "rebase-merges"),
                autosquash: false,
                root: root_flag,
                entries: Vec::new(),
                sequence_editor: None,
            };
            let mut saver = StashSaver::new(true);
            let mut outcome = history::rebase_branch(
                &state.executor,
                Path::new(&repo_root),
                &upstream,
                &rebase_options,
                &mut saver,
            )
            .await?;
            if matches!(outcome, OperationOutcome::LocalChanges { .. }) {
                match ask_smart_operation(&app, &state, &repo_root, "rebase", &outcome).await? {
                    Some(SmartPolicy::Smart) => {
                        let mut smart_saver = StashSaver::new(true);
                        outcome = rebased_core::ops::engine::smart_operation(
                            &state.executor,
                            Path::new(&repo_root),
                            || async {
                                let mut inner_saver = StashSaver::new(true);
                                history::rebase_branch(
                                    &state.executor,
                                    Path::new(&repo_root),
                                    &upstream,
                                    &rebase_options,
                                    &mut inner_saver,
                                )
                                .await
                            },
                            &mut smart_saver,
                        )
                        .await?;
                    }
                    Some(SmartPolicy::Force) => {
                        // `git rebase --force` does not exist: drop the
                        // blocking changes first, like Force Merge.
                        state
                            .executor
                            .run(Some(Path::new(&repo_root)), &["reset", "--hard"])
                            .await?;
                        let mut saver = StashSaver::new(true);
                        outcome = history::rebase_branch(
                            &state.executor,
                            Path::new(&repo_root),
                            &upstream,
                            &rebase_options,
                            &mut saver,
                        )
                        .await?;
                    }
                    _ => return Ok(json!({ "status": "cancelled" })),
                }
            }
            require_outcome_ok(&outcome)?;
            dialog::open_conflicts_if_any(&app, &state, &repo_root).await?;
            after_dialog_operation(&app, &state, &repo_root).await;
            Ok(outcome_json(&outcome))
        }
    });
    dialog_host::show_dialog(app, &state.dialogs, "ops.rebase", props, Some(methods)).await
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

    #[test]
    fn upstream_splits_into_remote_and_branch() {
        assert_eq!(
            split_upstream(Some("origin/feature/x")),
            (Some("origin".into()), Some("feature/x".into()))
        );
        assert_eq!(split_upstream(Some("origin")), (None, None));
        assert_eq!(split_upstream(Some("/main")), (None, None));
        assert_eq!(split_upstream(Some("origin/")), (None, None));
        assert_eq!(split_upstream(None), (None, None));
    }

    #[test]
    fn push_log_records_are_parsed_per_commit() {
        let out = "a1\u{1f}First change\u{1f}Jane\u{1f}jane@example.com\u{1f}1700000000\u{0}\n\
                   b2\u{1f}Second change\u{1f}John\u{1f}john@example.com\u{1f}1700000100\u{0}\n";
        let commits = parse_push_log(out);
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0]["hash"], "a1");
        assert_eq!(commits[0]["subject"], "First change");
        assert_eq!(commits[0]["authorEmail"], "jane@example.com");
        assert_eq!(commits[0]["date"], 1_700_000_000);
        assert_eq!(commits[1]["author"], "John");
        // Junk records (empty / hashless) never reach the dialog.
        assert!(parse_push_log("\u{0}\n\n").is_empty());
    }

    #[test]
    fn git_args_reject_option_like_and_blank_values() {
        assert!(validate_git_arg("main", "revision").is_ok());
        assert!(validate_git_arg("feature/x", "revision").is_ok());
        assert!(validate_git_arg("", "revision").is_err());
        assert!(validate_git_arg("   ", "revision").is_err());
        assert!(validate_git_arg("--hard", "revision").is_err());
        assert!(validate_git_arg("-D", "revision").is_err());
        assert!(validate_git_arg("a b", "revision").is_err());
        assert!(validate_git_arg("main\nstatus", "revision").is_err());
    }

    #[test]
    fn remote_names_reject_option_like_values() {
        assert!(validate_remote("origin", "https://example.com/r.git").is_ok());
        assert!(validate_remote("", "https://example.com/r.git").is_err());
        assert!(validate_remote("origin", "  ").is_err());
        assert!(validate_remote("--upload-pack=evil", "u").is_err());
        assert!(validate_remote("up stream", "u").is_err());
        assert!(validate_remote("a:b", "u").is_err());
    }
}
