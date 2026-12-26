//! `ops` namespace: the `ops.*` RPC entry points the shell calls directly
//! (`rebase` / `worktrees` / `clone` / `init`) and the host side of the
//! `ops.*` modal dialogs (push / pull / Update Project / merge / rebase /
//! reset / branches / tags / remotes / checkout revision / smart operation),
//! which run through `dialog.submit` instead of an RPC method per action.
//!
//! Operations that may stop with conflicts call
//! [`dialog::open_conflicts_if_any`] afterwards, so the iterative Conflicts
//! dialog pops up automatically (docs/CONTRACTS.md §6 flow).

use std::path::Path;
use std::sync::Arc;

use rebased_core::exec::ExecOptions;
use rebased_core::ops::branches;
use rebased_core::ops::engine::{self, OperationOutcome, RunOptions, SmartPolicy, StashSaver};
use rebased_core::ops::history;
use rebased_core::ops::rebase_editor::RebaseWorktreePin;
use rebased_core::ops::remote::{self, PullOptions, PushForce, PushSpec, PushTags};
use rebased_core::ops::update::{self, CleanWorkingTreePolicy, UpdateMethod};
use rebased_core::ops::worktrees;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::dialog_host::{self, DialogMethods, DialogStep};
use crate::errors::{bool_field, invalid, str_field, str_list_field, to_json, unknown_method};
use crate::events;
use crate::handlers::app::{typed_params, typed_result};
use crate::handlers::dialog::{self, PushPreviewGeneration};
use crate::handlers::{require_open_repo, require_repo};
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
        "rebase" => rebase(app, state, params).await,
        "worktrees" => worktrees_op(state, params).await,
        "clone" => clone_repo(state, params).await,
        "init" => init_repo(state, params).await,
        other => Err(unknown_method("ops", other)),
    }
}

// ---------------------------------------------------------------- update / reset outcomes

fn update_outcome_json(outcome: &update::UpdateOutcome) -> Value {
    match outcome {
        update::UpdateOutcome::Operation(op) => outcome_json(op),
        update::UpdateOutcome::Skipped { reason } => {
            json!({ "status": "skipped", "reason": reason })
        }
    }
}

// ---------------------------------------------------------------- rebase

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
        keep_empty: false,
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

// ---------------------------------------------------------------- worktrees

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
                params.get("lock").and_then(Value::as_bool).unwrap_or(true),
                str_field(&params, "reason").as_deref(),
            )
            .await?;
            Ok(Value::Null)
        }
        other => Err(invalid(format!("ops.worktrees: unknown op {other:?}"))),
    }
}

fn require_clone_field(params: &Value, field: &str, reject_ext: bool) -> Result<String, RpcError> {
    let raw = params
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("ops.clone requires a {field}")))?;
    if raw.chars().any(char::is_control) {
        return Err(invalid(format!(
            "ops.clone {field} contains illegal characters"
        )));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(invalid(format!("ops.clone requires a {field}")));
    }
    if trimmed.starts_with('-') {
        return Err(invalid(format!("ops.clone {field} cannot start with '-'")));
    }
    if reject_ext && trimmed.to_ascii_lowercase().starts_with("ext::") {
        return Err(invalid("ops.clone does not allow the ext:: protocol"));
    }
    Ok(trimmed.to_string())
}

async fn clone_repo(state: &AppState, params: Value) -> Result<Value, RpcError> {
    let url = require_clone_field(&params, "url", true)?;
    let dir = require_clone_field(&params, "dir", false)?;
    let depth = params
        .get("depth")
        .and_then(Value::as_u64)
        .map(|d| d as u32);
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

// ---------------------------------------------------------------- outcomes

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
        let _ = tauri_specta::Event::emit(
            &crate::handlers::branches::BranchesStateEvent { state: branches },
            app,
        );
    }
    let _ = crate::handlers::commit::broadcast_state(app, state).await;
}

/// Both remote and branch names may contain slashes. Only Git's tracking
/// configuration tells us where one ends and the other begins.
async fn configured_upstream(
    repo: &rebased_core::repo::Repository,
    branch: &str,
) -> Result<(Option<String>, Option<String>), RpcError> {
    let remote = repo.get_config(&format!("branch.{branch}.remote")).await?;
    let merge = repo.get_config(&format!("branch.{branch}.merge")).await?;
    Ok((
        remote,
        merge.and_then(|name| name.strip_prefix("refs/heads/").map(str::to_owned)),
    ))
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

// Never serialize or Debug the destination URLs: they may contain credentials.
#[derive(Clone)]
struct ReviewedPush {
    repository: Arc<rebased_core::repo::Repository>,
    root: String,
    source: String,
    tip: String,
    remote: String,
    target: String,
    tracking: Option<String>,
    url: Vec<u8>,
}

type PushPreviews = std::collections::HashMap<String, tokio::sync::Mutex<PushPreview>>;

fn stale_push() -> RpcError {
    invalid("The Push target changed. Reopen Push to review it.")
}

pub(super) async fn push_url(
    state: &AppState,
    root: &str,
    remote: &str,
    fetch: bool,
) -> Result<Vec<u8>, RpcError> {
    let mut args = vec!["remote", "get-url", "--all"];
    if !fetch {
        args.push("--push");
    }
    args.extend(["--", remote]);
    let raw = state
        .executor
        .run_with(
            Some(Path::new(root)),
            &args,
            ExecOptions {
                quiet: true,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| stale_push())?
        .stdout;
    if !raw
        .strip_suffix(b"\n")
        .is_some_and(|url| !url.is_empty() && !url.contains(&b'\n'))
    {
        return Err(invalid("Select a remote with one unambiguous destination."));
    }
    Ok(raw)
}

/// Resolve literal refs only. A tag named refs/remotes/... or a symbolic
/// tracking alias must never supply a lease for a missing branch.
async fn push_oid(
    state: &AppState,
    root: &Path,
    reference: &str,
) -> Result<Option<String>, RpcError> {
    let output = state
        .executor
        .run_with(
            Some(root),
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)",
                reference,
            ],
            ExecOptions {
                quiet: true,
                ..Default::default()
            },
        )
        .await?;
    for line in output.stdout.split(|byte| *byte == b'\n') {
        let mut parts = line.split(|byte| *byte == 0);
        if parts.next() != Some(reference.as_bytes()) {
            continue;
        }
        let oid = parts.next().ok_or_else(stale_push)?;
        if !matches!(oid.len(), 40 | 64)
            || !oid.iter().all(u8::is_ascii_hexdigit)
            || parts.next() != Some(b"commit".as_slice())
            || parts.next() != Some(b"".as_slice())
        {
            return Err(stale_push());
        }
        return Ok(Some(
            String::from_utf8(oid.to_vec()).map_err(|_| stale_push())?,
        ));
    }
    Ok(None)
}

async fn push_range(
    state: &AppState,
    root: &str,
    remote_name: &str,
    target: &str,
    source: &str,
) -> Result<(Vec<Value>, ReviewedPush), RpcError> {
    validate_git_arg(remote_name, "The remote name")?;
    validate_git_arg(target, "The target branch")?;
    validate_git_arg(source, "The source ref")?;
    if target.starts_with("refs/") || target == "HEAD" {
        return Err(invalid("Select a branch name, not a full ref"));
    }
    let path = Path::new(root);
    state
        .executor
        .run_with(
            Some(path),
            &["check-ref-format", &format!("refs/heads/{target}")],
            ExecOptions {
                quiet: true,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| stale_push())?;
    let url = push_url(state, root, remote_name, false).await?;
    let tip = push_oid(state, path, &format!("refs/heads/{source}"))
        .await?
        .ok_or_else(stale_push)?;
    let tracking = push_oid(state, path, &format!("refs/remotes/{remote_name}/{target}")).await?;
    let range = match &tracking {
        Some(oid) => format!("{oid}..{tip}"),
        None => tip.clone(),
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
                ..Default::default()
            },
        )
        .await?;
    let commits = parse_push_log(&out.stdout_utf8());
    Ok((
        commits,
        ReviewedPush {
            repository: state.repos.get(root).ok_or_else(stale_push)?,
            root: root.into(),
            source: source.into(),
            remote: remote_name.into(),
            target: target.into(),
            tip,
            tracking,
            url,
        },
    ))
}

#[cfg(test)]
async fn push_commits(
    state: &AppState,
    root: &str,
    remote_name: &str,
    target: &str,
    source: &str,
) -> Result<(Vec<Value>, bool), RpcError> {
    let (commits, review) = push_range(state, root, remote_name, target, source).await?;
    Ok((commits, review.tracking.is_none()))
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
        OperationOutcome::LocalChanges { .. } => "Local changes would be overwritten".to_string(),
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
pub(crate) fn require_outcome_ok(outcome: &OperationOutcome) -> Result<(), RpcError> {
    match outcome {
        OperationOutcome::Error { .. } | OperationOutcome::LocalChanges { .. } => {
            Err(invalid(outcome_error_message(outcome)))
        }
        _ => Ok(()),
    }
}

/// Surfaces a failed Reset operation as a toast.
fn toast_outcome_error(app: &AppHandle, title: &str, outcome: &OperationOutcome) {
    if matches!(outcome, OperationOutcome::Error { .. }) {
        events::emit_error_toast(app, title, outcome_error_message(outcome));
    }
}

/// One repository entry in `ops.push` dialog props (`web/src/dialog/dialogs/ops/push.tsx`).
async fn push_dialog_repo_entry(
    state: &AppState,
    root: &str,
    info: &rebased_types::RepoInfo,
    branch_override: Option<&str>,
) -> Result<(Value, bool, Option<ReviewedPush>), RpcError> {
    let remotes = remote::list_remotes(&state.executor, Path::new(root)).await?;
    let names: Vec<String> = remotes.iter().map(|r| r.name.clone()).collect();
    let mut remote_branches = serde_json::Map::new();
    for name in &names {
        remote_branches.insert(
            name.clone(),
            json!(remote_branch_names(state, root, name).await?),
        );
    }
    let branch = branch_override
        .map(str::to_owned)
        .or_else(|| info.branch.clone());
    let (upstream_remote, upstream_branch) =
        if let (Some(branch), Some(repo)) = (branch.as_deref(), state.repos.get(root)) {
            configured_upstream(&repo, branch).await?
        } else {
            (None, None)
        };
    let missing_upstream_remote = upstream_remote
        .as_ref()
        .is_some_and(|name| !names.contains(name));
    let upstream_remote = upstream_remote.filter(|name| names.contains(name));
    let upstream_branch = upstream_remote.as_ref().and(upstream_branch);
    let has_upstream = if branch_override.is_some() {
        upstream_remote.is_some() && upstream_branch.is_some()
    } else {
        info.upstream.is_some()
    };
    let remote_name = upstream_remote
        .or_else(|| {
            (!missing_upstream_remote)
                .then(|| remote::default_remote(&remotes))
                .flatten()
        })
        .unwrap_or_default();
    let target = upstream_branch
        .or_else(|| branch.clone())
        .unwrap_or_default();
    let problem = if missing_upstream_remote {
        Some("The configured upstream remote is unavailable")
    } else if info.empty {
        Some("The repository has no commits")
    } else if branch.is_none() {
        Some("Checkout a branch to push")
    } else if remote_name.is_empty() {
        Some("The repository has no remote")
    } else {
        None
    };
    let (commits, review) = if problem.is_some() {
        (Vec::new(), None)
    } else {
        let (commits, review) = push_range(
            state,
            root,
            &remote_name,
            &target,
            branch.as_deref().unwrap_or("HEAD"),
        )
        .await?;
        (commits, Some(review))
    };
    let is_new = review.as_ref().is_some_and(|plan| plan.tracking.is_none());
    let force_allowed = branch.is_some();
    let entry = json!({
        "root": root,
        "name": info.name,
        "source": branch.unwrap_or_else(|| "HEAD".to_string()),
        "remote": remote_name,
        "target": target,
        "remotes": names,
        "remoteBranches": remote_branches,
        "commits": commits,
        "isNew": is_new,
        "hasUpstream": has_upstream,
        "checked": true,
        "problem": problem,
    });
    Ok((entry, force_allowed, review))
}

/// `ops.push` dialog props (`web/src/dialog/dialogs/ops/push.tsx`).
#[cfg(test)]
pub async fn push_dialog_props(
    state: &AppState,
    root: &str,
    info: &rebased_types::RepoInfo,
) -> Result<Value, RpcError> {
    let (entry, force_allowed, _) = push_dialog_repo_entry(state, root, info, None).await?;
    Ok(json!({
        "title": format!("Push — {}", info.name),
        "repos": [entry],
        "tagsMode": "none",
        "runHooks": true,
        "forceAllowed": force_allowed,
    }))
}

/// `ops.push` dialog props for one or more repositories targeting a specific branch.
#[cfg(test)]
pub async fn push_dialog_props_for_branches(
    state: &AppState,
    targets: &[(String, Option<String>)],
) -> Result<Value, RpcError> {
    Ok(prepare_push_dialog(state, targets).await?.0)
}

async fn prepare_push_dialog(
    state: &AppState,
    targets: &[(String, Option<String>)],
) -> Result<(Value, PushPreviews), RpcError> {
    let mut previews = PushPreviews::new();
    let mut entries = Vec::with_capacity(targets.len());
    let mut single_name: Option<String> = None;
    let mut force_allowed = false;
    for (root, branch_override) in targets {
        let (root, repo) = require_repo(state, Some(root.clone()))?;
        // An external checkout can beat the repository watcher. Only implicit
        // sources depend on the current branch; explicit context rows do not.
        if branch_override.is_none() {
            repo.refresh_checked().await.map_err(|_| stale_push())?;
        }
        let info = repo.info();
        if single_name.is_none() {
            single_name = Some(info.name.clone());
        }
        let (entry, allowed, review) =
            push_dialog_repo_entry(state, &root, &info, branch_override.as_deref()).await?;
        let mut preview = PushPreview::new(&entry);
        preview.review = review;
        previews.insert(root, tokio::sync::Mutex::new(preview));
        force_allowed |= allowed;
        entries.push(entry);
    }
    let title = if entries.len() == 1 {
        format!("Push — {}", single_name.unwrap_or_default())
    } else {
        "Push".to_string()
    };
    Ok((
        json!({
            "title": title,
            "repos": entries,
            "tagsMode": "none",
            "runHooks": true,
            "forceAllowed": force_allowed,
        }),
        previews,
    ))
}

impl ReviewedPush {
    async fn verify_endpoint(&self, state: &AppState, recovery: bool) -> Result<(), RpcError> {
        if !state
            .repos
            .get(&self.root)
            .is_some_and(|repo| Arc::ptr_eq(&repo, &self.repository))
        {
            return Err(stale_push());
        }
        if push_url(state, &self.root, &self.remote, false).await? != self.url
            || (recovery && push_url(state, &self.root, &self.remote, true).await? != self.url)
        {
            return Err(stale_push());
        }
        Ok(())
    }

    async fn start(
        &self,
        state: &AppState,
        spec: &PushSpec,
    ) -> Result<remote::PushOutcome, RpcError> {
        self.verify_endpoint(state, spec.force.is_some()).await?;
        let path = Path::new(&self.root);
        let live = push_oid(state, path, &format!("refs/heads/{}", self.source)).await?;
        if live.as_ref() != Some(&self.tip) {
            return Err(stale_push());
        }
        let lease = if spec.force == Some(PushForce::Lease) {
            let expected = self.tracking.as_deref().ok_or_else(|| {
                invalid("No reviewed remote tip. Fetch and review the branch before Force Push.")
            })?;
            let map = state
                .executor
                .run_with(
                    Some(path),
                    &[
                        "config",
                        "--get-all",
                        &format!("remote.{}.fetch", self.remote),
                    ],
                    ExecOptions {
                        quiet: true,
                        ..Default::default()
                    },
                )
                .await
                .map_err(|_| stale_push())?;
            if map.stdout != format!("+refs/heads/*:refs/remotes/{}/*\n", self.remote).as_bytes() {
                return Err(invalid(
                    "Cannot verify a force lease with custom tracking mappings.",
                ));
            }
            Some(expected)
        } else {
            None
        };
        remote::push_reviewed(&state.executor, path, spec, &RunOptions::default(), lease)
            .await
            .map_err(Into::into)
    }

    async fn verify_checkout(&self, state: &AppState, oid: &str) -> Result<(), RpcError> {
        self.verify_endpoint(state, true).await?;
        let live = PullDestination::read(state, &self.root).await?;
        if live.branch != self.source || live.head != oid {
            return Err(stale_push());
        }
        engine::ensure_operation_idle(&state.executor, Path::new(&self.root)).await?;
        Ok(())
    }

    async fn rejection(
        &self,
        state: &AppState,
        first: &remote::PushOutcome,
    ) -> Result<Value, RpcError> {
        if !first.needs_update {
            return Err(invalid(push_error_message(first)));
        }
        self.verify_checkout(state, &self.tip).await?;
        let range = self
            .tracking
            .as_ref()
            .map_or_else(|| self.tip.clone(), |oid| format!("{oid}..{}", self.tip));
        let has_merges = state
            .executor
            .run_with(
                Some(Path::new(&self.root)),
                &["rev-list", "--merges", "--count", &range],
                ExecOptions {
                    quiet: true,
                    ..Default::default()
                },
            )
            .await?
            .stdout_utf8()
            .trim()
            != "0";
        Ok(
            json!({"root": self.root, "branch": self.source, "remote": self.remote,
            "target": self.target, "hasMerges": has_merges}),
        )
    }

    async fn recover(
        &self,
        state: &AppState,
        spec: &PushSpec,
        choice: Option<&Value>,
    ) -> Result<remote::PushOutcome, RpcError> {
        let rebase = match choice.and_then(|v| v["button"].as_str()) {
            Some("merge") => false,
            Some("rebase") => true,
            _ => return Err(invalid("Push rejected. No recovery was requested.")),
        };
        self.verify_checkout(state, &self.tip).await?;
        let path = Path::new(&self.root);
        let pulled = remote::pull_reviewed(
            &state.executor,
            path,
            &self.remote,
            &format!("refs/heads/{}", self.target),
            &PullOptions {
                rebase,
                autostash: true,
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await?;
        if !pulled.outcome.is_success() {
            return Err(invalid(outcome_error_message(&pulled.outcome)));
        }
        let source = pulled.after.ok_or_else(stale_push)?;
        self.verify_checkout(state, &source).await?;
        // Recovery grants one ordinary fast-forward retry only. Never reuse
        // the force flag or re-send tags already handled by the first Push.
        let retry = PushSpec {
            source,
            force: None,
            tags: None,
            ..spec.clone()
        };
        let outcome =
            remote::push_reviewed(&state.executor, path, &retry, &RunOptions::default(), None)
                .await?;
        if !outcome.is_ok() {
            return Err(invalid(push_error_message(&outcome)));
        }
        Ok(outcome)
    }
}

async fn push_with_recovery(
    app: &AppHandle,
    state: &AppState,
    review: &ReviewedPush,
    spec: &PushSpec,
    committed: bool,
) -> Result<remote::PushOutcome, RpcError> {
    let first = review.start(state, spec).await?;
    if first.is_ok() {
        return Ok(first);
    }
    if committed {
        return Err(invalid(push_error_message(&first)));
    }
    let props = review.rejection(state, &first).await?;
    let choice =
        dialog_host::show_dialog(app, &state.dialogs, "ops.pushRejected", props, None).await?;
    let result = review.recover(state, spec, choice.as_ref()).await;
    if result.is_err() && choice.is_some() {
        dialog::open_conflicts_if_any(app, state, &review.root).await?;
    }
    result
}

async fn reviewed_pushes(
    previews: &PushPreviews,
    payload: &Value,
) -> Result<Vec<(ReviewedPush, PushSpec, bool, u32)>, RpcError> {
    let entries = payload["repos"]
        .as_array()
        .filter(|e| !e.is_empty())
        .ok_or_else(stale_push)?;
    let force = match &payload["force"] {
        Value::Null => None,
        v if v == "lease" => Some(PushForce::Lease),
        _ => return Err(invalid("Only Force Push with lease is supported.")),
    };
    let tags = match str_field(payload, "tags").as_deref() {
        Some("all") => Some(PushTags::All),
        Some("current") => Some(PushTags::Current),
        _ => None,
    };
    let mut seen = std::collections::HashSet::new();
    let mut requests = Vec::new();
    for entry in entries {
        let root = entry["root"].as_str().ok_or_else(stale_push)?;
        let preview = previews.get(root).ok_or_else(stale_push)?.lock().await;
        let plan = preview.review.as_ref().ok_or_else(stale_push)?;
        if !seen.insert(root)
            || entry["source"] != plan.source
            || entry["target"] != plan.target
            || entry["remote"] != plan.remote
            || plan.root != root
        {
            return Err(stale_push());
        }
        let spec = PushSpec {
            remote: plan.remote.clone(),
            source: plan.tip.clone(),
            target: plan.target.clone(),
            force,
            tags,
            no_verify: !payload["runHooks"].as_bool().unwrap_or(true),
            set_upstream: false,
        };
        requests.push((
            plan.clone(),
            spec,
            bool_field(entry, "setUpstream"),
            preview.outgoing.len() as u32,
        ));
    }
    Ok(requests)
}

fn push_progress_error(results: &[Value], root: &str, mut error: RpcError) -> RpcError {
    let pushed: Vec<_> = results
        .iter()
        .filter(|row| row["ok"] == true)
        .filter_map(|row| row["root"].as_str())
        .collect();
    if !pushed.is_empty() {
        error.message = format!(
            "Already pushed: {}. Stopped at {root}: {}",
            pushed.join(", "),
            error.message
        );
    }
    error
}

/// Runs the submitted `ops.push` payload.
async fn push_submit(
    app: &AppHandle,
    state: &AppState,
    payload: &Value,
    expected: Option<&rebased_core::commit::service::CommitPushTarget>,
    previews: &PushPreviews,
) -> Result<Value, RpcError> {
    let requests = reviewed_pushes(previews, payload).await?;
    let multi = requests.len() > 1;
    let mut results = Vec::new();
    for (plan, spec, set_upstream, count) in requests {
        if expected.is_some_and(|target| target.head != plan.tip) {
            return Err(stale_push());
        }
        let root = &plan.root;
        let source = &plan.source;
        let is_new = plan.tracking.is_none();
        let attempt = push_with_recovery(app, state, &plan, &spec, expected.is_some()).await;
        after_dialog_operation(app, state, root).await;
        let outcome = attempt.map_err(|error| {
            if expected.is_some() {
                invalid(format!(
                    "Committed, not pushed: {}. Retry Push or cancel to review later.",
                    error.message
                ))
            } else {
                push_progress_error(&results, root, error)
            }
        })?;
        if set_upstream && outcome.is_ok() {
            let upstream = format!("refs/remotes/{}/{}", spec.remote, spec.target);
            state
                .executor
                .run(
                    Some(Path::new(root)),
                    &["branch", "--set-upstream-to", &upstream, &plan.source],
                )
                .await
                .map_err(|error| {
                    push_progress_error(
                        &results,
                        root,
                        invalid(format!(
                            "Pushed successfully, but setting upstream failed: {error}"
                        )),
                    )
                })?;
        }
        if outcome.is_ok() {
            let repo_label = state
                .repos
                .get(root)
                .map(|r| r.info().name)
                .unwrap_or_else(|| root.clone());
            let title = if multi {
                format!("Push ({repo_label})")
            } else {
                "Push".to_string()
            };
            events::emit_info_toast(
                app,
                &title,
                remote::push_success_message(
                    &PushSpec {
                        source: source.clone(),
                        ..spec
                    },
                    count,
                    is_new,
                    outcome.refs.iter().any(|row| row.flag == "+"),
                ),
            );
        }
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
    open_push_dialog_inner(app, state, vec![(root.to_string(), None)], None).await
}

pub async fn open_push_dialog_for_branch(
    app: &AppHandle,
    state: &AppState,
    roots: &[String],
    branch: &str,
) -> Result<Option<Value>, RpcError> {
    let targets: Vec<(String, Option<String>)> = roots
        .iter()
        .map(|root| (root.clone(), Some(branch.to_string())))
        .collect();
    open_push_dialog_inner(app, state, targets, None).await
}

pub async fn open_push_dialog_for_commit(
    app: &AppHandle,
    state: &AppState,
    target: &rebased_core::commit::service::CommitPushTarget,
) -> Result<Option<Value>, RpcError> {
    verify_commit_push_target(state, target).await?;
    open_push_dialog_inner(
        app,
        state,
        vec![(target.root.clone(), None)],
        Some(target.clone()),
    )
    .await
}

async fn verify_commit_push_target(
    state: &AppState,
    target: &rebased_core::commit::service::CommitPushTarget,
) -> Result<(), RpcError> {
    let (_, repo) = require_repo(state, Some(target.root.clone()))?;
    repo.refresh_checked().await?;
    let info = repo.info();
    if info.branch.as_deref() != Some(&target.branch)
        || info.head_hash.as_deref() != Some(&target.head)
    {
        return Err(invalid(
            "The committed branch or HEAD changed. Open Push again to review the current target.",
        ));
    }
    Ok(())
}

/// One per open Push dialog and root. Only paths and revisions from a reviewed
/// outgoing range can be opened; never infer newest^ or trust client endpoints.
struct PushPreview {
    review: Option<ReviewedPush>,
    root: String,
    source: String,
    remotes: Vec<String>,
    outgoing: Vec<String>,
    generation: PushPreviewGeneration,
    files: Option<(Vec<rebased_types::Change>, String, String)>,
}

impl PushPreview {
    fn new(row: &Value) -> Self {
        Self {
            review: None,
            root: str_field(row, "root").unwrap_or_default(),
            source: str_field(row, "source").unwrap_or_default(),
            remotes: str_list_field(row, "remotes"),
            outgoing: row["commits"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| str_field(c, "hash"))
                .collect(),
            generation: PushPreviewGeneration::default(),
            files: None,
        }
    }

    async fn retarget(&mut self, state: &AppState, payload: &Value) -> Result<Value, RpcError> {
        // IPC order need not match the order of user gestures. An old request
        // arriving late must not invalidate a newer, already reviewed file list.
        let target_generation: u32 = serde_json::from_value(payload["targetGeneration"].clone())
            .map_err(|_| invalid("Missing Push target generation"))?;
        if target_generation <= self.generation.target {
            return Err(invalid("The Push target has changed"));
        }
        self.generation = PushPreviewGeneration {
            target: target_generation,
            selection: 0,
        };
        self.files = None;
        self.outgoing.clear();
        self.review = None;
        let remote = str_field(payload, "remote").unwrap_or_default();
        let target = str_field(payload, "target").unwrap_or_default();
        if payload["root"] != self.root
            || payload["source"] != self.source
            || !self.remotes.contains(&remote)
            || target.is_empty()
        {
            return Err(invalid("Select a valid Push target in this repository"));
        }
        let (commits, review) =
            push_range(state, &self.root, &remote, &target, &self.source).await?;
        let is_new = review.tracking.is_none();
        self.review = Some(review);
        self.outgoing = commits
            .iter()
            .filter_map(|c| str_field(c, "hash"))
            .collect();
        Ok(json!({ "commits": commits, "isNew": is_new }))
    }

    async fn changes(&mut self, state: &AppState, payload: &Value) -> Result<Value, RpcError> {
        let generation: PushPreviewGeneration =
            serde_json::from_value(payload["pushPreview"].clone())
                .map_err(|_| invalid("Missing Push file generation"))?;
        if generation.target != self.generation.target
            || generation.selection <= self.generation.selection
        {
            return Err(invalid("The Push selection has changed"));
        }
        self.generation = generation;
        self.files = None;
        let hashes = str_list_field(payload, "hashes");
        let mut outgoing = self.outgoing.iter();
        if hashes.is_empty()
            || !hashes
                .iter()
                .all(|hash| outgoing.any(|allowed| allowed == hash))
        {
            return Err(invalid("Select outgoing Push commits in display order"));
        }
        let repo = Path::new(&self.root);
        let (changes, left, right) =
            rebased_core::log::load_changes(&state.executor, repo, &hashes, |_| None).await?;
        if left == rebased_core::log::EMPTY_TREE {
            let oldest = hashes.last().expect("non-empty selection");
            let raw = state
                .executor
                .run(Some(repo), &["cat-file", "commit", oldest])
                .await?
                .stdout_utf8();
            if raw
                .lines()
                .take_while(|l| !l.is_empty())
                .any(|l| l.starts_with("parent "))
            {
                return Err(invalid("The selected commit's parent is unavailable"));
            }
        }
        let mut rows = Vec::new();
        for change in &changes {
            let mut row = to_json(change)?;
            row["hash"] = json!(right);
            rows.push(row);
        }
        self.files = Some((changes, left, right));
        Ok(Value::Array(rows))
    }

    fn diff(&self, payload: &Value) -> Result<crate::windows::DiffWindowRequest, RpcError> {
        if payload["pushPreview"] != json!(self.generation) {
            return Err(invalid("The Push selection has changed"));
        }
        let (changes, left, right) = self
            .files
            .as_ref()
            .ok_or_else(|| invalid("Refresh the Push file list"))?;
        let row = &payload["change"];
        let change = changes
            .iter()
            .find(|c| {
                row["root"] == self.root && payload["hash"] == *right && row["path"] == c.path
            })
            .ok_or_else(|| invalid("The selected file is not in this Push preview"))?;
        crate::handlers::validate_repo_content_path(&self.root, &change.path)?;
        let mut request =
            crate::windows::DiffWindowRequest::diff(&self.root, &change.path, left, right);
        if let Some(old) = &change.old_path {
            crate::handlers::validate_repo_content_path(&self.root, old)?;
            request.old_path = Some(old.clone());
        }
        Ok(request)
    }
}

async fn open_push_dialog_inner(
    app: &AppHandle,
    state: &AppState,
    targets: Vec<(String, Option<String>)>,
    expected: Option<rebased_core::commit::service::CommitPushTarget>,
) -> Result<Option<Value>, RpcError> {
    if targets.is_empty() {
        return Err(invalid("ops.push: select a repository to push"));
    }
    let (props, previews) = prepare_push_dialog(state, &targets).await?;
    let previews = Arc::new(previews);
    let app_handle = app.clone();
    let methods: DialogMethods = Arc::new(move |id, method, payload| {
        let app = app_handle.clone();
        let previews = Arc::clone(&previews);
        let expected = expected.clone();
        Box::pin(async move {
            let state = app.state::<AppState>();
            match method.as_str() {
                "commits" | "commitChanges" | "showDiff" => {
                    let address = if method == "showDiff" {
                        &payload["change"]
                    } else {
                        &payload
                    };
                    let root =
                        require_open_repo(&state, address["root"].as_str().unwrap_or_default())?;
                    let mut preview = previews
                        .get(&root)
                        .ok_or_else(|| invalid("This repository is not in the Push dialog"))?
                        .lock()
                        .await;
                    if !state.dialogs.is_pending(&id) {
                        return Ok(DialogStep::KeepOpen);
                    }
                    let reply = match method.as_str() {
                        "commits" => preview.retarget(&state, &payload).await?,
                        "commitChanges" => preview.changes(&state, &payload).await?,
                        _ => {
                            crate::windows::open_diff_window(&app, &preview.diff(&payload)?)?;
                            Value::Null
                        }
                    };
                    Ok(DialogStep::Reply(reply))
                }
                "submit" => {
                    if let Some(target) = &expected {
                        let entries = payload
                            .get("repos")
                            .and_then(Value::as_array)
                            .ok_or_else(|| invalid("Push requires the committed repository"))?;
                        if entries.len() != 1
                            || str_field(&entries[0], "root").as_deref() != Some(&target.root)
                            || str_field(&entries[0], "source").as_deref() != Some(&target.branch)
                        {
                            return Err(invalid("Push target does not match the committed branch"));
                        }
                        verify_commit_push_target(&state, target).await?;
                    }
                    let value =
                        push_submit(&app, &state, &payload, expected.as_ref(), &previews).await?;
                    Ok(DialogStep::Resolve(value))
                }
                _ => Ok(DialogStep::KeepOpen),
            }
        })
    });
    dialog_host::show_dialog(app, &state.dialogs, "ops.push", props, Some(methods)).await
}

async fn reset_confirm_details(
    exec: &rebased_core::exec::GitExecutor,
    root: &str,
    name: &str,
    preview: &update::ResetPreview,
) -> Option<(String, String)> {
    let branch = preview.branch();
    let upstream = preview
        .upstream()
        .strip_prefix("refs/remotes/")
        .unwrap_or(preview.upstream());
    let head = preview.head();
    let target = preview.target();
    let out = exec
        .run(
            Some(Path::new(root)),
            &[
                "log",
                "--format=%H %s",
                "-n",
                "21",
                &format!("{target}..{head}"),
                "--",
            ],
        )
        .await
        .ok()?;
    let commits: Vec<String> = out
        .stdout_utf8()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    let head_short = &head[..head.len().min(8)];
    let message = format!(
        "Reset branch '{branch}' in '{name}' to '{upstream}'? Local commits not on '{upstream}' will leave this branch."
    );
    let mut details = vec![
        format!("Repository: {name} ({root})"),
        format!("Branch: {branch} (HEAD: {head})"),
        format!("Target upstream: {upstream} (last known before fetch: {target})"),
        format!("Recovery: git reflog (or git reset --hard {head_short})"),
    ];
    if commits.is_empty() {
        details.push("Local-only commits leaving branch: (none)".to_string());
    } else {
        if commits.len() > 20 {
            details.push("Local-only commits leaving branch (showing the first 20):".into());
        } else {
            details.push(format!(
                "Local-only commits leaving branch ({}):",
                commits.len()
            ));
        }
        details.extend(commits.into_iter().take(20).map(|line| format!("  {line}")));
    }
    Some((message, details.join("\n")))
}

async fn confirm_reset_to_remote_branch<F>(
    state: &AppState,
    root: &str,
    confirm: impl FnOnce(Value) -> F,
) -> Result<Option<update::ResetRemoteResult>, RpcError>
where
    F: std::future::Future<Output = Result<Option<Value>, RpcError>>,
{
    let (root, repo) = require_repo(state, Some(root.to_string()))?;
    let preview = update::ResetPreview::read(&state.executor, repo.root())
        .await
        .map_err(|_| invalid("Cannot preview the upstream. Reset cancelled."))?;
    let (message, details) =
        reset_confirm_details(&state.executor, &root, &repo.info().name, &preview)
            .await
            .ok_or_else(|| invalid("Cannot preview the upstream. Reset cancelled."))?;
    let props = dialog::confirm_props(
        "Reset to the Remote Branch",
        &message,
        &[("Reset", true), ("Cancel", false)],
        Some(&details),
    );
    if confirm(props)
        .await?
        .as_ref()
        .and_then(dialog::chosen_button)
        .as_deref()
        != Some("Reset")
    {
        return Ok(None);
    }
    let result = update::reset_to_remote_branch(&state.executor, preview, || {
        state
            .repos
            .get(&root)
            .is_some_and(|current| Arc::ptr_eq(&repo, &current))
    })
    .await?;
    if let update::UpdateOutcome::Operation(outcome) = &result.outcome {
        require_outcome_ok(outcome)?;
    }
    Ok(Some(result))
}

struct ReviewedUpdate {
    root: String,
    repository: Arc<rebased_core::repo::Repository>,
    target: Option<update::ResetPreview>,
}

async fn update_project_preview(
    state: &AppState,
    root: &str,
) -> Result<(ReviewedUpdate, Value), RpcError> {
    let (root, repo) = require_repo(state, Some(root.to_string()))?;
    let target = update::ResetPreview::read(&state.executor, Path::new(&root))
        .await
        .ok();
    let props = json!({
        "method": "merge",
        "saveChanges": "stash",
        "repos": [root],
        "branch": target.as_ref().map(|preview| preview.branch()),
        "upstream": target.as_ref().map(|preview| preview.upstream()),
        "canReset": target.is_some(),
    });
    Ok((
        ReviewedUpdate {
            root,
            repository: repo,
            target,
        },
        props,
    ))
}

impl ReviewedUpdate {
    async fn submit(
        &self,
        state: &AppState,
        payload: &Value,
    ) -> Result<update::UpdateResult, RpcError> {
        let target = self.target.as_ref().ok_or_else(|| {
            invalid(
                "Cannot verify the tracked branch. Check the upstream and reopen Update Project.",
            )
        })?;
        let method = match payload["method"].as_str() {
            Some("merge") => UpdateMethod::Merge,
            Some("rebase") => UpdateMethod::Rebase,
            _ => return Err(invalid("Select Merge or Rebase.")),
        };
        let policy = match payload["saveChanges"].as_str() {
            Some("shelve") => CleanWorkingTreePolicy::Shelve,
            Some("stash") => CleanWorkingTreePolicy::Stash,
            _ => return Err(invalid("Select how to save local changes.")),
        };
        let result = update::update_reviewed(&state.executor, target, method, policy, || {
            state
                .repos
                .get(&self.root)
                .is_some_and(|repo| Arc::ptr_eq(&repo, &self.repository))
        })
        .await?;
        match &result.outcome {
            update::UpdateOutcome::Skipped { reason } => return Err(invalid(reason.clone())),
            update::UpdateOutcome::Operation(outcome) => require_outcome_ok(outcome)?,
        }
        Ok(result)
    }
}

/// Present the actual recovery status, not just the Git integration step.
/// Errors before integration are reported inline by dialog.submit instead.
fn update_notice(root: &str, result: &update::UpdateResult) -> Option<(bool, String)> {
    let (error, detail) = match &result.outcome {
        update::UpdateOutcome::Operation(OperationOutcome::Success { .. }) => {
            let restored = result.restore.as_ref()?;
            if restored.is_success() {
                (false, restored.output().to_string())
            } else {
                (
                    true,
                    format!(
                        "Update completed, but restoring local changes needs attention. {}",
                        restored.output()
                    ),
                )
            }
        }
        update::UpdateOutcome::Operation(outcome) => {
            (true, format!("Update stopped. {}", outcome.output()))
        }
        update::UpdateOutcome::Skipped { reason } => (true, reason.clone()),
    };
    Some((error, format!("{root}\n{detail}")))
}

/// Opens `ops.update` (`Git > Update Project…` / the toolbar `Update`):
/// merge or rebase the incoming changes, optionally reset to the remote
/// branch.
pub async fn open_update_project_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
) -> Result<Option<Value>, RpcError> {
    let (review, props) = update_project_preview(state, root).await?;
    let app_handle = app.clone();
    let review = Arc::new(review);
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let review = review.clone();
        async move {
            let state = app.state::<AppState>();
            let root = require_open_repo(&state, &review.root)?;
            let value = if str_field(&payload, "button").as_deref() == Some("reset") {
                let Some(result) = confirm_reset_to_remote_branch(&state, &root, |props| {
                    dialog_host::show_dialog(&app, &state.dialogs, "confirm", props, None)
                })
                .await?
                else {
                    return Ok(json!({ "cancelled": true }));
                };
                dialog::open_conflicts_if_any(&app, &state, &root).await?;
                json!({
                    "outcome": update_outcome_json(&result.outcome),
                    "before": result.before,
                    "after": result.after,
                })
            } else {
                let attempt = review.submit(&state, &payload).await;
                after_dialog_operation(&app, &state, &root).await;
                let result = attempt?;
                if let Some((error, message)) = update_notice(&root, &result) {
                    if error {
                        events::emit_error_toast(&app, "Update Project", message);
                    } else {
                        events::emit_info_toast(&app, "Update Project", message);
                    }
                }
                dialog::open_conflicts_if_any(&app, &state, &root).await?;
                return Ok(json!({"results": [{
                    "root": root, "commits": result.commits, "files": result.files,
                    "outcome": update_outcome_json(&result.outcome),
                    "restore": result.restore.as_ref().map(outcome_json),
                    "savedChangesKept": result.saved_changes_kept,
                }]}));
            };
            after_dialog_operation(&app, &state, &root).await;
            Ok(value)
        }
    });
    dialog_host::show_dialog(app, &state.dialogs, "ops.update", props, Some(methods)).await
}

#[derive(Clone)]
enum ResetTarget {
    Log(Arc<super::log::LogResetTarget>, String),
    Editable(HistoryDialog, RebaseWorktreePin),
}

impl ResetTarget {
    async fn apply(
        &self,
        state: &AppState,
        root: &str,
        payload: &Value,
    ) -> Result<OperationOutcome, RpcError> {
        let _guard = state.commit.lock().await;
        let root = require_open_repo(state, root)?;
        if payload.get("root").is_some_and(|value| value != &root) {
            return Err(invalid("Reset repository changed. Reopen the dialog."));
        }
        let mode = match str_field(payload, "mode").as_deref() {
            Some("soft") => history::ResetMode::Soft,
            Some("mixed") => history::ResetMode::Mixed,
            Some("hard") => history::ResetMode::Hard,
            Some("keep") => history::ResetMode::Keep,
            _ => return Err(invalid("Select a reset mode.")),
        };
        let target = str_field(payload, "target")
            .ok_or_else(|| invalid("ops.reset: select a commit to reset to"))?;
        validate_git_arg(&target, "The reset target")?;
        let oid = match self {
            Self::Log(pin, tab_id) => {
                pin.verify_reset(state, tab_id, &target, mode).await?;
                target
            }
            Self::Editable(checkout, worktree) => {
                // A bare filename can be a valid pathspec to mixed reset. Resolve
                // unambiguous commit-ishes first; only send Git a full commit ID.
                if checkout.resolve_root(state, payload).await? != root
                    || super::log::capture_log_rebase_worktree(state, &root).await? != *worktree
                {
                    return Err(invalid("The reset worktree changed. Reopen the dialog."));
                }
                validate_history_revision(state, &root, &target, "The reset target").await?
            }
        };
        Ok(history::reset_head(&state.executor, Path::new(&root), mode, &oid).await?)
    }
}

/// Opens `ops.reset` (`Git > Reset HEAD…`, the log's
/// `Reset Current Branch to Here…`).
pub(crate) async fn open_reset_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    fixed: Option<(Arc<super::log::LogResetTarget>, String)>,
) -> Result<Option<Value>, RpcError> {
    let (root, repo) = require_repo(state, Some(root.to_string()))?;
    repo.load_info().await?;
    let info = repo.info();
    let editable = fixed.is_none();
    let (target, commits) = match fixed {
        Some((pin, tab_id)) if pin.root == root => {
            let commits = pin.reset_preview(state, &tab_id).await?;
            (ResetTarget::Log(pin, tab_id), commits)
        }
        Some(_) => return Err(invalid("Reset repository changed. Reopen the Log menu.")),
        None => (
            ResetTarget::Editable(
                HistoryDialog::new(&repo, &info),
                RebaseWorktreePin::capture(repo.root(), repo.git_dir())?,
            ),
            Vec::new(),
        ),
    };
    let props = json!({
        "root": root,
        "commits": commits,
        "branch": info.branch.unwrap_or_else(|| "HEAD".to_string()),
        "editable": editable,
    });
    let app_handle = app.clone();
    let root_owned = root.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let root = root_owned.clone();
        let target = target.clone();
        async move {
            let state = app.state::<AppState>();
            let outcome = target.apply(&state, &root, &payload).await?;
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

fn checkout_revision_preview(
    state: &AppState,
    root: &str,
) -> Result<(HistoryDialog, Value), RpcError> {
    use rebased_types::RefType::{Local, Remote, Tag};
    let (root, repo) = require_repo(state, Some(root.to_string()))?;
    let items = branch_items(&repo, &[Local, Remote, Tag], None);
    Ok((
        HistoryDialog::new(&repo, &repo.info()),
        json!({"root":root,"refs":items}),
    ))
}

/// Keep picker values qualified until validation. Only an exact local branch
/// needs its short name for checkout, otherwise Git would detach HEAD.
async fn checkout_revision_input(
    state: &AppState,
    pin: &HistoryDialog,
    payload: &Value,
) -> Result<(String, String, String), RpcError> {
    let root = pin.resolve_root(state, payload).await?;
    let value = str_field(payload, "ref")
        .map(|revision| revision.trim().to_string())
        .filter(|revision| !revision.is_empty())
        .ok_or_else(|| invalid("ops.checkoutRevision: enter a revision"))?;
    let hash = validate_history_revision(state, &root, &value, "The checkout revision").await?;
    let revision =
        if value.starts_with("refs/heads/") && engine::is_valid_branch_name(&value).is_none() {
            validated_local_name(state, &root, &value).await?
        } else {
            value
        };
    Ok((root, revision, hash))
}

async fn checkout_reviewed_revision(
    state: &AppState,
    reviewed: &(String, String, String),
    policy: SmartPolicy,
) -> Result<OperationOutcome, RpcError> {
    refuse_unsafe_checkout_force(policy)?;
    let (root, revision, _) = reviewed;
    let mut saver = StashSaver::new(true);
    let outcome = branches::checkout_tag_or_revision(
        &state.executor,
        Path::new(root),
        revision,
        policy,
        &mut saver,
    )
    .await?
    .ok_or_else(|| invalid(format!("ops.checkoutRevision: unknown revision {revision}")))?;
    // A retry can expose a second, ignored blocker. Keep the exact path
    // and Smart's checkpoint/recovery note instead of a generic failure.
    if policy == SmartPolicy::Smart {
        if let OperationOutcome::LocalChanges { output, .. } = &outcome {
            return Err(invalid(output.clone()));
        }
    }
    Ok(outcome)
}

fn refuse_unsafe_checkout_force(policy: SmartPolicy) -> Result<(), RpcError> {
    if matches!(policy, SmartPolicy::Force) {
        return Err(invalid(
            "Force checkout is unavailable because it can discard changes outside this list.",
        ));
    }
    Ok(())
}

/// Opens `ops.checkoutRevision` (`Git > Checkout Tag or Revision…`, the
/// Branches popup action and the log's `Checkout Revision…`).
pub async fn open_checkout_revision_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
) -> Result<Option<Value>, RpcError> {
    let (pin, props) = checkout_revision_preview(state, root)?;
    let app_handle = app.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let pin = pin.clone();
        async move {
            let state = app.state::<AppState>();
            let reviewed = checkout_revision_input(&state, &pin, &payload).await?;
            let (root, _, hash) = &reviewed;
            let mut outcome =
                checkout_reviewed_revision(&state, &reviewed, SmartPolicy::Fail).await?;
            if matches!(outcome, OperationOutcome::LocalChanges { .. }) {
                match ask_smart_operation(&app, &state, root, "checkout", &outcome, Some(hash))
                    .await?
                {
                    Some(policy) => {
                        if checkout_revision_input(&state, &pin, &payload).await? != reviewed {
                            return Err(invalid("Checkout revision changed. Select it again."));
                        }
                        outcome = checkout_reviewed_revision(&state, &reviewed, policy).await?;
                    }
                    None => return Ok(json!({ "status": "cancelled" })),
                }
            }
            require_outcome_ok(&outcome)?;
            dialog::open_conflicts_if_any(&app, &state, root).await?;
            after_dialog_operation(&app, &state, root).await;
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

fn smart_operation_props(
    root: &str,
    operation: &str,
    outcome: &OperationOutcome,
    revision: Option<&str>,
) -> Option<Value> {
    let OperationOutcome::LocalChanges {
        files, untracked, ..
    } = outcome
    else {
        return None;
    };
    if operation == "checkout" || operation == "merge" {
        Some(
            json!({ "operation": operation, "files": files, "untracked": untracked,
            "root": root, "revision": revision }),
        )
    } else {
        Some(json!({ "operation": operation, "files": files, "untracked": untracked }))
    }
}

fn smart_operation_choice(
    operation: &str,
    value: Option<&Value>,
) -> Result<Option<SmartPolicy>, RpcError> {
    let policy = match value
        .and_then(|value| str_field(value, "button"))
        .as_deref()
    {
        Some("smart") => SmartPolicy::Smart,
        Some("force") => SmartPolicy::Force,
        _ => return Ok(None),
    };
    if operation == "checkout" {
        refuse_unsafe_checkout_force(policy)?;
    }
    Ok(Some(policy))
}

/// Opens the blocker review. Checkout may preserve changes with Smart or cancel;
/// Git's unrestricted `checkout --force` cannot honor the displayed file scope.
pub async fn ask_smart_operation(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    operation: &str,
    outcome: &OperationOutcome,
    revision: Option<&str>,
) -> Result<Option<SmartPolicy>, RpcError> {
    let Some(props) = smart_operation_props(root, operation, outcome, revision) else {
        return Ok(None);
    };
    let value =
        dialog_host::show_dialog(app, &state.dialogs, "ops.smartOperation", props, None).await?;
    smart_operation_choice(operation, value.as_ref())
}

async fn apply_merge_smart_policy(
    exec: &rebased_core::exec::GitExecutor,
    repo_root: &Path,
    branch: &str,
    flags: &[String],
    message: Option<String>,
    policy: Option<SmartPolicy>,
) -> Result<Option<OperationOutcome>, RpcError> {
    let Some(policy) = policy else {
        return Ok(None);
    };
    let mut saver = StashSaver::new(true);
    let options = merge_options_from_flags(flags, message, policy);
    let outcome = history::merge_branch(exec, repo_root, branch, &options, &mut saver).await?;
    Ok(Some(outcome))
}

async fn apply_rebase_smart_policy(
    exec: &rebased_core::exec::GitExecutor,
    repo_root: &Path,
    upstream: &str,
    rebase_options: &history::RebaseBranchOptions,
    policy: Option<SmartPolicy>,
) -> Result<Option<OperationOutcome>, RpcError> {
    match policy {
        Some(SmartPolicy::Smart) => {
            history::ensure_stable_stash_paths(exec, repo_root).await?;
            let mut smart_saver = StashSaver::new(true);
            let outcome = rebased_core::ops::engine::smart_operation(
                exec,
                repo_root,
                || history::rebase_dialog_branch(exec, repo_root, upstream, rebase_options),
                &mut smart_saver,
            )
            .await?;
            Ok(Some(outcome))
        }
        Some(SmartPolicy::Force) => Err(invalid(
            "Force rebase is unavailable because it could discard unrelated changes. Use Smart Rebase or preserve your changes first.",
        )),
        _ => Ok(None),
    }
}

/// Opens `ops.notFullyMerged`: `true` = force delete the branch.
pub async fn confirm_force_delete_branch(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    name: &str,
    base: &str,
    commits: &[engine::UnmergedCommit],
) -> Result<bool, RpcError> {
    let props = json!({
        "root":root, "branch": name,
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

// Fetch uses the first configured URL, whereas config --get returns the last.
// Preserve spaces and count even empty duplicate values.
async fn remote_fetch_urls(
    state: &AppState,
    root: &Path,
    name: &str,
) -> Result<Vec<String>, RpcError> {
    let out = state
        .executor
        .run_with(
            Some(root),
            &[
                "config",
                "--null",
                "--get-all",
                &format!("remote.{name}.url"),
            ],
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    match out.exit_code {
        0 => Ok(out
            .stdout_utf8()
            .split_terminator('\0')
            .map(str::to_owned)
            .collect()),
        1 => Ok(Vec::new()),
        _ => Err(invalid("Could not read the configured remote URLs")),
    }
}

/// Rows of the `ops.remotes` dialog (all open repositories).
async fn remote_rows(state: &AppState) -> Result<Vec<Value>, RpcError> {
    let mut rows = Vec::new();
    for repo in state.repos.repositories() {
        let root = repo.root().to_string_lossy().into_owned();
        let name = repo.name().to_string();
        for reference in remote::list_remotes(&state.executor, repo.root()).await? {
            // The editor runs set-url (not --push). Use the stored fetch URL rather
            // than the push endpoint or an expanded insteadOf URL from remote -v.
            let urls = remote_fetch_urls(state, repo.root(), &reference.name).await?;
            rows.push(json!({
                "root": root,
                "repo": name,
                "name": reference.name,
                "url": urls.first().unwrap_or(&reference.fetch_url),
                "multipleUrls": urls.len() > 1,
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
    open_targeted_remotes_dialog(app, state, &json!({ "root": root })).await
}

async fn remotes_dialog_props(state: &AppState, target: &Value) -> Result<Value, RpcError> {
    let root = require_open_repo(state, target["root"].as_str().unwrap_or_default())?;
    let remotes = remote_rows(state).await?;
    let remote = str_field(target, "remote");
    let edit = bool_field(target, "edit");
    if target.get("remote").is_some() || edit {
        let name = remote
            .as_deref()
            .ok_or_else(|| invalid("Select a remote"))?;
        if !remotes
            .iter()
            .any(|row| row["root"] == root && row["name"] == name)
        {
            return Err(invalid(
                "The selected remote is no longer available in this repository",
            ));
        }
    }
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
    Ok(
        json!({ "remotes": remotes, "repos": repos, "initialRoot": root, "initialRemote": remote, "edit": edit }),
    )
}

async fn edit_dialog_remote(state: &AppState, payload: &Value) -> Result<String, RpcError> {
    let root = require_open_repo(state, &str_field(payload, "root").unwrap_or_default())?;
    let name = str_field(payload, "name").unwrap_or_default();
    let url = str_field(payload, "url").unwrap_or_default();
    let old_name = str_field(payload, "oldName").unwrap_or_else(|| name.clone());
    validate_remote(&name, &url)?;
    validate_remote(&old_name, &url)?;
    // Recheck before rename: set-url can fail for multiple values, leaving a partial rename.
    if remote_fetch_urls(state, Path::new(&root), &old_name)
        .await?
        .len()
        != 1
    {
        return Err(invalid("Editing requires one configured fetch URL"));
    }
    remote::edit_remote(&state.executor, Path::new(&root), &old_name, &name, &url).await?;
    Ok(root)
}

// Keep configuration (which can contain private URLs) strictly host-side.
// Compare only the chosen repository. A background refresh in A must not
// redirect, or silently authorize a different operation in B.
#[derive(PartialEq, Eq)]
struct RemoteState {
    config: Vec<u8>,
    tracking: String,
}

impl RemoteState {
    async fn read(state: &AppState, root: &Path) -> Result<Self, RpcError> {
        let config = state
            .executor
            .run_with(
                Some(root),
                &[
                    "config",
                    "--null",
                    "--get-regexp",
                    r"^(remote\.|branch\..*\.(remote|merge|pushremote)$)",
                ],
                ExecOptions {
                    quiet: true,
                    allow_failure: true,
                    ..Default::default()
                },
            )
            .await?;
        if !matches!(config.exit_code, 0 | 1) {
            return Err(invalid("Cannot verify remote configuration."));
        }
        let refs = state
            .executor
            .run_with(
                Some(root),
                &[
                    "for-each-ref",
                    "--format=%(refname)%00%(objectname)%00%(symref)",
                    "refs/remotes/",
                ],
                ExecOptions {
                    quiet: true,
                    ..Default::default()
                },
            )
            .await?;
        Ok(Self {
            config: config.stdout,
            tracking: String::from_utf8(refs.stdout)
                .map_err(|_| invalid("Cannot verify remote tracking refs."))?,
        })
    }

    fn verify_namespace(&self, old: &str, new: Option<&str>) -> Result<(), RpcError> {
        // Git renames the config *before* attempting the ref transaction, and
        // remove can delete refs matched by a custom fetch outside this remote.
        let overlap = |left: &str, right: &str| {
            left == right
                || left.starts_with(&format!("{right}/"))
                || right.starts_with(&format!("{left}/"))
        };
        let collision = || {
            invalid("Remote tracking names overlap. Review remote configuration before continuing.")
        };
        let config = std::str::from_utf8(&self.config).map_err(|_| collision())?;
        for item in config.split_terminator('\0') {
            let (key, value) = item.split_once('\n').unwrap_or((item, ""));
            let Some((remote, field)) = key
                .strip_prefix("remote.")
                .and_then(|key| key.rsplit_once('.'))
            else {
                continue;
            };
            if remote != old
                && (overlap(remote, old) || new.is_some_and(|name| overlap(remote, name)))
            {
                return Err(collision());
            }
            // Negative and source-only fetch specs don't own a destination.
            if field != "fetch" || value.starts_with('^') {
                continue;
            }
            let Some((_, dst)) = value.split_once(':').filter(|(_, dst)| !dst.is_empty()) else {
                continue;
            };
            if remote == old {
                if !dst.starts_with(&format!("refs/remotes/{old}/")) {
                    return Err(invalid(
                        "Cannot safely change a remote with a custom fetch destination.",
                    ));
                }
                continue;
            }
            // A differently named remote can own refs in either namespace.
            // For wildcard destinations, only the literal prefix is certain.
            let shares = |name: &str| {
                let namespace = format!("refs/remotes/{name}");
                match dst.split_once('*') {
                    Some((prefix, _)) => {
                        namespace.starts_with(prefix)
                            || prefix.starts_with(&format!("{namespace}/"))
                    }
                    None => overlap(dst, &namespace),
                }
            };
            if shares(old) || new.is_some_and(shares) {
                return Err(collision());
            }
        }
        if let Some(name) = new {
            for line in self.tracking.lines() {
                let reference = line.split('\0').next().unwrap_or_default();
                if reference
                    .strip_prefix("refs/remotes/")
                    .is_some_and(|r| overlap(r, name))
                {
                    return Err(collision());
                }
            }
        }
        Ok(())
    }
}

struct RemoteReview(
    std::collections::HashMap<String, (Arc<rebased_core::repo::Repository>, RemoteState)>,
);

impl RemoteReview {
    async fn read(state: &AppState) -> Result<Self, RpcError> {
        let mut reviews = std::collections::HashMap::new();
        for repo in state.repos.repositories() {
            let root = repo.root().to_string_lossy().into_owned();
            let snapshot = RemoteState::read(state, repo.root()).await?;
            reviews.insert(root, (repo.clone(), snapshot));
        }
        Ok(Self(reviews))
    }

    async fn apply(
        &mut self,
        state: &AppState,
        method: &str,
        payload: &Value,
    ) -> Result<(String, Vec<Value>), RpcError> {
        let repo_root = require_open_repo(state, &str_field(payload, "root").unwrap_or_default())?;
        let stale =
            || invalid("Remote configuration or tracking refs changed. Reopen Git Remotes.");
        let (repo, review) = self.0.get(&repo_root).ok_or_else(stale)?;
        if !state
            .repos
            .get(&repo_root)
            .is_some_and(|current| Arc::ptr_eq(&current, repo))
            || &RemoteState::read(state, repo.root()).await? != review
        {
            return Err(stale());
        }
        if repo
            .common_dir()
            .join("config.lock")
            .try_exists()
            .unwrap_or(true)
        {
            return Err(invalid("Git configuration is locked. No changes made."));
        }
        let name = payload["name"].as_str().ok_or_else(stale)?;
        validate_git_arg(name, "The remote name")?;
        match method {
            "addRemote" => {
                let url = str_field(payload, "url").unwrap_or_default();
                validate_remote(name, &url)?;
                remote::add_remote(&state.executor, repo.root(), name, url.trim()).await?;
            }
            "editRemote" => {
                let old = payload["oldName"].as_str().ok_or_else(stale)?;
                validate_git_arg(old, "The original remote name")?;
                if old != name {
                    review.verify_namespace(old, Some(name))?;
                }
                edit_dialog_remote(state, payload).await?;
            }
            "removeRemote" => {
                review.verify_namespace(name, None)?;
                remote::remove_remote(&state.executor, repo.root(), name).await?;
            }
            _ => return Err(stale()),
        }
        let (review, rows) = async {
            let review = Self::read(state).await?;
            let rows = remote_rows(state).await?;
            Ok::<_, RpcError>((review, rows))
        }
        .await
        .map_err(|_| {
            invalid("Remote changed but refresh failed. Reopen Git Remotes before retrying.")
        })?;
        *self = review;
        Ok((repo_root, rows))
    }
}

pub(super) async fn open_targeted_remotes_dialog(
    app: &AppHandle,
    state: &AppState,
    target: &Value,
) -> Result<Option<Value>, RpcError> {
    let review = Arc::new(tokio::sync::Mutex::new(RemoteReview::read(state).await?));
    let props = remotes_dialog_props(state, target).await?;
    let app_handle = app.clone();
    let methods: DialogMethods = Arc::new(move |_id, method, payload| {
        let app = app_handle.clone();
        let review = review.clone();
        Box::pin(async move {
            match method.as_str() {
                "submit" => return Ok(DialogStep::Resolve(Value::Null)),
                "editRemote" | "removeRemote" | "addRemote" => {}
                _ => return Ok(DialogStep::KeepOpen),
            }
            let state = app.state::<AppState>();
            let (root, rows) = review.lock().await.apply(&state, &method, &payload).await?;
            after_dialog_operation(&app, &state, &root).await;
            Ok(DialogStep::Reply(json!(rows)))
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
    // Include names outside the picker too: Merge doesn't offer tags, but
    // Git can still prefer a tag over the branch that was selected.
    let refs = repo.refs();
    let mut counts = std::collections::HashMap::new();
    for reference in &refs {
        *counts.entry(&reference.name).or_insert(0usize) += 1;
    }
    for reference in &refs {
        if !kinds.contains(&reference.ref_type) {
            continue;
        }
        if reference.ref_type == rebased_types::RefType::Local
            && exclude.is_some_and(|name| name == reference.name || reference.current == Some(true))
        {
            continue;
        }
        let icon = if reference.ref_type == rebased_types::RefType::Tag {
            "nodes/tag"
        } else {
            "general/vcs"
        };
        // Only the label may be abbreviated. The identity selected by the
        // user must survive changes to other namespaces while the dialog is open.
        let label = if counts[&reference.name] > 1 {
            &reference.full_name
        } else {
            &reference.name
        };
        items.push(json!({ "value": reference.full_name, "label": label, "icon": icon }));
    }
    items.sort_by(|a, b| a["label"].as_str().cmp(&b["label"].as_str()));
    items.dedup_by(|a, b| a["value"] == b["value"]);
    items
}

/// Both history dialogs show one repository and operate on its current branch.
#[derive(Clone)]
struct HistoryDialog {
    repo: std::sync::Weak<rebased_core::repo::Repository>,
    branch: Option<String>,
    head: Option<String>,
}

impl HistoryDialog {
    fn new(repo: &Arc<rebased_core::repo::Repository>, info: &rebased_types::RepoInfo) -> Self {
        Self {
            repo: Arc::downgrade(repo),
            branch: info.branch.clone(),
            head: info.head_hash.clone(),
        }
    }

    async fn resolve_root(&self, state: &AppState, payload: &Value) -> Result<String, RpcError> {
        let stale = || invalid("The repository or current branch changed. Reopen the dialog.");
        let repo = self.repo.upgrade().ok_or_else(stale)?;
        let root = repo.root().to_string_lossy().into_owned();
        if payload
            .get("root")
            .is_some_and(|value| value.as_str() != Some(&root))
        {
            return Err(stale());
        }
        repo.load_info().await?;
        let info = repo.info();
        if info.branch != self.branch
            || info.head_hash != self.head
            || !state
                .repos
                .get(&root)
                .is_some_and(|current| Arc::ptr_eq(&repo, &current))
        {
            return Err(stale());
        }
        Ok(root)
    }
}

async fn history_ref_exists(
    state: &AppState,
    root: &str,
    reference: &str,
) -> Result<bool, RpcError> {
    let out = state
        .executor
        .run_with(
            Some(Path::new(root)),
            &["show-ref", "--verify", "--quiet", reference],
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    Ok(out.exit_code == 0)
}

/// Also validate hand-typed revisions. Git can successfully resolve an
/// ambiguous shorthand to the tag; force ambiguity diagnostics on for this query.
pub(super) async fn validate_history_revision(
    state: &AppState,
    root: &str,
    value: &str,
    context: &str,
) -> Result<String, RpcError> {
    validate_git_arg(value, context)?;
    // rev-parse also tries refs/tags/<input> when a formerly present
    // full branch name disappears. Never let that retarget a picker item.
    if value.starts_with("refs/")
        && engine::is_valid_branch_name(value).is_none()
        && !history_ref_exists(state, root, value).await?
    {
        return Err(invalid(format!(
            "{context} '{value}' is no longer available."
        )));
    }
    let result = state
        .executor
        .run_with(
            Some(Path::new(root)),
            &[
                "-c",
                "core.warnAmbiguousRefs=true",
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{value}^{{commit}}"),
            ],
            ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    if result.exit_code != 0 || !result.stderr.trim().is_empty() {
        return Err(invalid(format!("{context} '{value}' is unknown or ambiguous. Select a full ref or enter a commit hash.")));
    }
    Ok(result.stdout_utf8().trim_end().to_owned())
}

async fn history_switch_branch(
    state: &AppState,
    root: &str,
    value: &str,
) -> Result<String, RpcError> {
    validate_history_revision(state, root, value, "The branch to rebase").await?;
    validated_local_name(state, root, value).await
}

// Only after validating the exact revision above.
async fn validated_local_name(
    state: &AppState,
    root: &str,
    value: &str,
) -> Result<String, RpcError> {
    // Unlike a base, checkout needs a local branch name, not refs/heads/X
    // (which could detach HEAD) or a path, remote, tag or commit.
    let branch = value.strip_prefix("refs/heads/").unwrap_or(value);
    if engine::is_valid_branch_name(branch).is_some()
        || branch.starts_with("refs/")
        || (branch == value
            && !history_ref_exists(state, root, &format!("refs/heads/{branch}")).await?)
    {
        return Err(invalid("Select an existing local branch."));
    }
    Ok(branch.to_owned())
}

fn dialog_onto(payload: &Value, flags: &[String]) -> Result<Option<String>, RpcError> {
    if !flags.iter().any(|f| f == "onto") {
        return Ok(None);
    }
    if flags.iter().any(|f| f == "root" || f == "interactive") {
        return Err(invalid(
            "Cannot combine --onto with --root or interactive rebase in this dialog.",
        ));
    }
    let onto = str_field(payload, "onto").ok_or_else(|| invalid("Select a new base"))?;
    validate_git_arg(&onto, "The new base")?;
    Ok(Some(onto))
}

fn merge_dialog_preview(
    state: &AppState,
    root: &str,
    initial_branch: Option<String>,
) -> Result<(HistoryDialog, Value), RpcError> {
    let (root, repo) = require_repo(state, Some(root.to_string()))?;
    let info = repo.info();
    let current = info.branch.clone();
    let items = branch_items(
        &repo,
        &[
            rebased_types::RefType::Local,
            rebased_types::RefType::Remote,
        ],
        current.as_deref(),
    );
    let initial_branch = initial_branch.as_deref().and_then(|seed| {
        let mut matches = items
            .iter()
            .filter_map(|item| item["value"].as_str())
            .filter(|full| {
                *full == seed
                    || (!seed.starts_with("refs/")
                        && (full.strip_prefix("refs/heads/") == Some(seed)
                            || full.strip_prefix("refs/remotes/") == Some(seed)))
            });
        let selected = matches.next()?;
        matches.next().is_none().then(|| selected.to_owned())
    });
    let mut branches = serde_json::Map::new();
    branches.insert(root.clone(), json!(items));
    let props = json!({
        "repos": [{ "root": root, "name": info.name, "branch": info.branch.as_deref().unwrap_or_default() }],
        "root": root,
        "branches": branches,
        "initialBranch": initial_branch,
    });
    Ok((HistoryDialog::new(&repo, &info), props))
}

async fn resolve_merge_source(
    state: &AppState,
    target: &HistoryDialog,
    payload: &Value,
    branch: &str,
) -> Result<(String, String), RpcError> {
    let root = target.resolve_root(state, payload).await?;
    let path = Path::new(&root);
    if engine::detect_operation(&state.executor, path).await
        != rebased_types::OngoingOperation::None
    {
        return Err(invalid("Finish the current Git operation before merging."));
    }
    if let Some(current) = &target.branch {
        if engine::get_config(
            &state.executor,
            path,
            &format!("branch.{current}.mergeOptions"),
        )
        .await
        .is_some_and(|value| !value.is_empty())
        {
            return Err(invalid("This branch has custom merge options. Review them before merging from the command line."));
        }
    }
    let source = validate_history_revision(state, &root, branch, "The merge branch").await?;
    Ok((root, source))
}

async fn run_merge_dialog<Fut>(
    state: &AppState,
    target: &HistoryDialog,
    payload: &Value,
    prompt: impl FnOnce(Value) -> Fut,
) -> Result<Option<(String, OperationOutcome)>, RpcError>
where
    Fut: std::future::Future<Output = Result<Option<Value>, RpcError>>,
{
    let branch = str_field(payload, "branch")
        .map(|branch| branch.trim().to_string())
        .filter(|branch| !branch.is_empty())
        .ok_or_else(|| invalid("The merge branch should be selected."))?;
    let flags = str_list_field(payload, "options");
    let message = str_field(payload, "message")
        .map(|message| message.trim().to_string())
        .filter(|message| !message.is_empty());
    let (root, source, props) = {
        let _guard = state.commit.lock().await;
        let (root, source) = resolve_merge_source(state, target, payload, &branch).await?;
        let path = Path::new(&root);
        let mut options = merge_options_from_flags(&flags, message.clone(), SmartPolicy::Fail);
        // Only a forced fast-forward can defer ignored-file protection to
        // --no-overwrite-ignore. Keep the configured no-ff behavior intact.
        if !options.no_ff
            && !options.squash
            && matches!(
                engine::get_config(&state.executor, path, "merge.ff")
                    .await
                    .as_deref(),
                None | Some("true" | "only")
            )
            && engine::is_ancestor(&state.executor, path, "HEAD", &source).await
        {
            options.ff_only = true;
        }
        let outcome = history::merge_branch(
            &state.executor,
            path,
            &source,
            &options,
            &mut StashSaver::new(true),
        )
        .await?;
        let revision = format!("{branch} ({source})");
        let Some(props) = smart_operation_props(&root, "merge", &outcome, Some(&revision)) else {
            return Ok(Some((root, outcome)));
        };
        // Ignored paths cannot be protected by a Smart stash.
        history::ensure_stable_stash_paths(&state.executor, path).await?;
        (root, source, props)
    };
    // Do not hold the mutation lock while the user decides.
    let reply = prompt(props).await?;
    let Some(policy) = smart_operation_choice("merge", reply.as_ref())? else {
        return Ok(None);
    };
    let _guard = state.commit.lock().await;
    let (checked_root, checked_source) =
        resolve_merge_source(state, target, payload, &branch).await?;
    if checked_root != root || checked_source != source {
        return Err(invalid(
            "The merge source or operation changed. Reopen the dialog and review the revision.",
        ));
    }
    let outcome = apply_merge_smart_policy(
        &state.executor,
        Path::new(&root),
        &source,
        &flags,
        message,
        Some(policy),
    )
    .await?;
    Ok(outcome.map(|outcome| (root, outcome)))
}

/// Opens `ops.merge` (`Git > Merge…`).
pub async fn open_merge_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
    initial_branch: Option<String>,
) -> Result<Option<Value>, RpcError> {
    let (target, props) = merge_dialog_preview(state, root, initial_branch)?;
    let app_handle = app.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let target = target.clone();
        async move {
            let state = app.state::<AppState>();
            let result = run_merge_dialog(&state, &target, &payload, |props| {
                dialog_host::show_dialog(&app, &state.dialogs, "ops.smartOperation", props, None)
            })
            .await?;
            let Some((repo_root, outcome)) = result else {
                return Ok(json!({ "status": "cancelled" }));
            };
            require_outcome_ok(&outcome)?;
            dialog::open_conflicts_if_any(&app, &state, &repo_root).await?;
            after_dialog_operation(&app, &state, &repo_root).await;
            Ok(outcome_json(&outcome))
        }
    });
    dialog_host::show_dialog(app, &state.dialogs, "ops.merge", props, Some(methods)).await
}

/// Pull writes to the checked-out branch, not the source branch from the picker.
/// Read the full symbolic ref (a same-named tag can change --short output).
#[derive(Clone, Debug, PartialEq, Eq)]
struct PullDestination {
    root: String,
    branch: String,
    head: String,
}

impl PullDestination {
    async fn read(state: &AppState, root: &str) -> Result<Self, RpcError> {
        let root = require_open_repo(state, root)?;
        let checkout = state
            .executor
            .run_with(
                Some(Path::new(&root)),
                &["symbolic-ref", "-q", "HEAD"],
                ExecOptions {
                    quiet: true,
                    allow_failure: true,
                    ..Default::default()
                },
            )
            .await?;
        let unavailable =
            || invalid("Checkout a local branch with a commit. Reopen the Pull dialog.");
        let reference = std::str::from_utf8(&checkout.stdout).map_err(|_| unavailable())?;
        let branch = reference
            .trim_end()
            .strip_prefix("refs/heads/")
            .filter(|name| checkout.exit_code == 0 && !name.is_empty())
            .ok_or_else(unavailable)?;
        let head = engine::rev_parse(&state.executor, Path::new(&root), "HEAD")
            .await
            .ok_or_else(unavailable)?;
        Ok(Self {
            root,
            branch: branch.to_owned(),
            head,
        })
    }
}

async fn pull_dialog_props(
    state: &AppState,
    root: &str,
) -> Result<(PullDestination, Value), RpcError> {
    let (root, repo) = require_repo(state, Some(root.to_string()))?;
    let target = PullDestination::read(state, &root).await?;
    let remotes = remote::list_remotes(&state.executor, Path::new(&root)).await?;
    let names: Vec<String> = remotes.iter().map(|r| r.name.clone()).collect();
    let (upstream_remote, upstream_branch) = configured_upstream(&repo, &target.branch).await?;
    // Never pair a vanished upstream's branch with another remote by default.
    let default_remote = upstream_remote
        .or_else(|| remote::default_remote(&remotes))
        .filter(|name| names.contains(name))
        .unwrap_or_default();
    let mut remote_branches = serde_json::Map::new();
    for name in &names {
        remote_branches.insert(
            name.clone(),
            json!(remote_branch_names(state, &root, name).await?),
        );
    }
    let default_branch = upstream_branch.as_deref().unwrap_or(&target.branch);
    let props = json!({
        "repos": [{ "root": root, "name": repo.info().name, "branch": target.branch }],
        "root": root,
        "remotes": { (root.clone()): names },
        "remoteBranches": { (root.clone()): remote_branches },
        "defaultRemote": { (root.clone()): default_remote },
        "defaultBranch": { (root): default_branch },
        "options": [],
    });
    Ok((target, props))
}

async fn submit_pull(
    state: &AppState,
    target: &PullDestination,
    payload: &Value,
) -> Result<remote::PullResult, RpcError> {
    let repo_root = &target.root;
    if payload["root"] != *repo_root {
        return Err(invalid("Pull target changed. Reopen the dialog."));
    }
    let remote_name = str_field(payload, "remote")
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| invalid("Select a remote to pull from"))?;
    let branch = str_field(payload, "branch")
        .map(|branch| branch.trim().to_string())
        .filter(|branch| !branch.is_empty())
        .ok_or_else(|| invalid("Select a branch to pull"))?;
    validate_git_arg(&remote_name, "The remote")?;
    validate_git_arg(&branch, "The pulled branch")?;
    if !remote::list_remotes(&state.executor, Path::new(repo_root))
        .await?
        .iter()
        .any(|candidate| candidate.name == remote_name)
    {
        return Err(invalid("Pull remote changed. Reopen the dialog."));
    }
    let flags = str_list_field(payload, "options");
    let options = pull_options_from_flags(&flags);
    if PullDestination::read(state, repo_root).await? != *target {
        return Err(invalid("Pull destination changed. Reopen the dialog."));
    }
    let result = remote::pull_reviewed(
        &state.executor,
        Path::new(repo_root),
        &remote_name,
        &branch,
        &options,
        &RunOptions::default(),
    )
    .await?;
    require_outcome_ok(&result.outcome)?;
    Ok(result)
}

/// Opens `ops.pull` (`Git > Pull…`).
pub async fn open_pull_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
) -> Result<Option<Value>, RpcError> {
    let (target, props) = pull_dialog_props(state, root).await?;
    let app_handle = app.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let target = target.clone();
        async move {
            let state = app.state::<AppState>();
            let result = submit_pull(&state, &target, &payload).await?;
            dialog::open_conflicts_if_any(&app, &state, &target.root).await?;
            after_dialog_operation(&app, &state, &target.root).await;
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

/// Maps `ops.merge` dialog option flags into [`history::MergeBranchOptions`].
fn merge_options_from_flags(
    flags: &[String],
    message: Option<String>,
    smart_policy: SmartPolicy,
) -> history::MergeBranchOptions {
    let has = |name: &str| flags.iter().any(|flag| flag == name);
    history::MergeBranchOptions {
        message: message.filter(|_| has("commit-msg")),
        no_commit: has("no-commit"),
        squash: has("squash"),
        no_ff: has("no-ff"),
        ff_only: has("ff-only"),
        no_verify: has("no-verify"),
        allow_unrelated_histories: has("allow-unrelated-histories"),
        smart_policy,
    }
}

/// Maps `ops.pull` dialog option flags into [`PullOptions`], keeping `--rebase`
/// mutually exclusive with merge-only flags (`ff-only`, `no-ff`, `squash`, `no-commit`).
fn pull_options_from_flags(flags: &[String]) -> PullOptions {
    let has = |name: &str| flags.iter().any(|flag| flag == name);
    let rebase = has("rebase");
    PullOptions {
        rebase,
        ff_only: !rebase && has("ff-only"),
        no_ff: !rebase && has("no-ff"),
        squash: !rebase && has("squash"),
        no_commit: !rebase && has("no-commit"),
        no_verify: has("no-verify"),
        autostash: true,
    }
}

fn rebase_dialog_preview(state: &AppState, root: &str) -> Result<(HistoryDialog, Value), RpcError> {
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
        "repos": [{ "root": root, "name": info.name, "branch": info.branch.as_deref().unwrap_or_default() }],
        "root": root,
        "refs": refs_map,
        "locals": locals_map,
        "initialUpstream": null,
        "initialOptions": [],
    });
    Ok((HistoryDialog::new(&repo, &info), props))
}

/// Freeze destinations across the optional Smart prompt. A name that
/// still exists but points to another commit is not the same review.
#[derive(PartialEq, Eq)]
struct RebaseSources {
    upstream: String,
    onto: Option<String>,
    source: Option<String>,
}

async fn rebase_sources(
    state: &AppState,
    root: &str,
    upstream: &str,
    onto: Option<&str>,
    source: Option<&str>,
) -> Result<RebaseSources, RpcError> {
    Ok(RebaseSources {
        upstream: validate_history_revision(state, root, upstream, "The rebase upstream").await?,
        onto: match onto {
            Some(value) => {
                Some(validate_history_revision(state, root, value, "The new base").await?)
            }
            None => None,
        },
        source: match source {
            Some(branch) => Some(
                validate_history_revision(
                    state,
                    root,
                    &format!("refs/heads/{branch}"),
                    "The branch to rebase",
                )
                .await?,
            ),
            None => None,
        },
    })
}

async fn start_reviewed_rebase(
    state: &AppState,
    target: &HistoryDialog,
    payload: &Value,
    upstream: &str,
    options: &history::RebaseBranchOptions,
) -> Result<OperationOutcome, RpcError> {
    let _guard = state.commit.lock().await;
    let root = target.resolve_root(state, payload).await?;
    let repo = Path::new(&root);
    if engine::detect_operation(&state.executor, repo).await
        != rebased_types::OngoingOperation::None
    {
        return Err(invalid("Finish the current Git operation before rebasing"));
    }
    // Preserve the existing Smart prompt. Do not let rebase.autoStash or
    // the legacy rebase helper save tracked edits before the user chooses it.
    let status = state
        .executor
        .run(
            Some(repo),
            &[
                "--no-optional-locks",
                "status",
                "--porcelain=v1",
                "-z",
                "--no-renames",
                "-uno",
            ],
        )
        .await?;
    if !status.stdout.is_empty() {
        return Ok(OperationOutcome::LocalChanges {
            files: status
                .stdout
                .split(|&b| b == 0)
                .filter_map(|line| line.get(3..))
                .map(|path| String::from_utf8_lossy(path).into_owned())
                .collect(),
            output: String::new(),
            untracked: false,
        });
    }
    Ok(history::rebase_dialog_branch(&state.executor, repo, upstream, options).await?)
}

fn rebase_dialog_options(
    flags: &[String],
    onto: Option<String>,
    switch_branch: Option<String>,
) -> history::RebaseBranchOptions {
    let has = |name: &str| flags.iter().any(|flag| flag == name);
    history::RebaseBranchOptions {
        onto,
        switch_branch,
        update_refs: has("update-refs"),
        rebase_merges: has("rebase-merges"),
        keep_empty: has("keep-empty"),
        root: has("root"),
        ..Default::default()
    }
}

/// Opens `ops.rebase` (`Git > Rebase…`).
pub async fn open_rebase_dialog(
    app: &AppHandle,
    state: &AppState,
    root: &str,
) -> Result<Option<Value>, RpcError> {
    let (target, props) = rebase_dialog_preview(state, root)?;
    let app_handle = app.clone();
    let methods = dialog::submit_operation(move |payload: Value| {
        let app = app_handle.clone();
        let target = target.clone();
        async move {
            let state = app.state::<AppState>();
            let repo_root = target.resolve_root(&state, &payload).await?;
            let flags = str_list_field(&payload, "options");
            let onto = dialog_onto(&payload, &flags)?;
            let upstream = str_field(&payload, "upstream")
                .map(|upstream| upstream.trim().to_string())
                .filter(|upstream| !upstream.is_empty());
            let switch = flags.iter().any(|flag| flag == "switch");
            if flags.iter().any(|flag| flag == "interactive") {
                if flags.iter().any(|flag| {
                    matches!(
                        flag.as_str(),
                        "update-refs" | "rebase-merges" | "keep-empty"
                    )
                }) {
                    return Err(invalid("Interactive rebase does not support --rebase-merges, --update-refs or --keep-empty. Remove those options first."));
                }
                if upstream.is_none() && !flags.iter().any(|flag| flag == "root") {
                    return Err(invalid("Select an upstream or explicitly choose --root"));
                }
                if switch {
                    return Err(invalid(
                        "Choose a branch before starting interactive rebase.",
                    ));
                }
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
                None => {
                    return Err(invalid(
                        "ops.rebase: select a branch or hash to rebase onto",
                    ))
                }
            };
            let switch_branch = if switch {
                let value = str_field(&payload, "branch")
                    .ok_or_else(|| invalid("Select a branch to switch to"))?;
                Some(history_switch_branch(&state, &repo_root, &value).await?)
            } else {
                None
            };
            let sources = rebase_sources(
                &state,
                &repo_root,
                &upstream,
                onto.as_deref(),
                switch_branch.as_deref(),
            )
            .await?;
            let rebase_options = rebase_dialog_options(&flags, sources.onto.clone(), switch_branch);
            let mut outcome = start_reviewed_rebase(
                &state,
                &target,
                &payload,
                &sources.upstream,
                &rebase_options,
            )
            .await?;
            if matches!(outcome, OperationOutcome::LocalChanges { .. }) {
                let policy =
                    ask_smart_operation(&app, &state, &repo_root, "rebase", &outcome, None).await?;
                let _guard = state.commit.lock().await;
                if policy.is_some() {
                    target.resolve_root(&state, &payload).await?;
                    if rebase_sources(
                        &state,
                        &repo_root,
                        &upstream,
                        onto.as_deref(),
                        rebase_options.switch_branch.as_deref(),
                    )
                    .await?
                        != sources
                        || engine::detect_operation(&state.executor, Path::new(&repo_root)).await
                            != rebased_types::OngoingOperation::None
                    {
                        return Err(invalid(
                            "The selected rebase refs or operation changed. Reopen the dialog.",
                        ));
                    }
                }
                match apply_rebase_smart_policy(
                    &state.executor,
                    Path::new(&repo_root),
                    &sources.upstream,
                    &rebase_options,
                    policy,
                )
                .await?
                {
                    Some(next) => outcome = next,
                    None => return Ok(json!({ "status": "cancelled" })),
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

// =====================================================================
// Stage 2A — strongly typed tauri-specta commands. `rebase` / `worktrees`
// keep a controlled `serde_json::Value` result because the underlying
// `OperationOutcome` is a tagged union whose shape varies by operation.
// =====================================================================

/// The finite set of `ops.worktrees` sub-operations (never a raw string).
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum OpsWorktreesAction {
    List,
    Create,
    Remove,
    Prune,
    Lock,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct OpsWorktreesParams {
    pub op: OpsWorktreesAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub force: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub lock: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct OpsRebaseParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub upstream: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub onto: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub options: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub rebase_root: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub update_refs: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub rebase_merges: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub interactive: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub autosquash: Option<bool>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct OpsCloneParams {
    pub url: String,
    pub dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub depth: Option<u32>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct OpsInitParams {
    pub dir: String,
}

#[tauri::command]
#[specta::specta]
pub async fn ops_rebase(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: OpsRebaseParams,
) -> Result<serde_json::Value, crate::rpc::RpcError> {
    dispatch(
        &app,
        state.inner(),
        "rebase",
        Some(typed_params(&params, "ops.rebase")?),
    )
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn ops_worktrees(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: OpsWorktreesParams,
) -> Result<serde_json::Value, crate::rpc::RpcError> {
    dispatch(
        &app,
        state.inner(),
        "worktrees",
        Some(typed_params(&params, "ops.worktrees")?),
    )
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn ops_clone(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: OpsCloneParams,
) -> Result<rebased_types::RepoSummary, crate::rpc::RpcError> {
    let value = dispatch(
        &app,
        state.inner(),
        "clone",
        Some(typed_params(&params, "ops.clone")?),
    )
    .await?;
    typed_result(value, "ops.clone")
}

#[tauri::command]
#[specta::specta]
pub async fn ops_init(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    params: OpsInitParams,
) -> Result<rebased_types::RepoSummary, crate::rpc::RpcError> {
    let value = dispatch(
        &app,
        state.inner(),
        "init",
        Some(typed_params(&params, "ops.init")?),
    )
    .await?;
    typed_result(value, "ops.init")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support;
    use crate::test_state;
    use std::path::PathBuf;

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

    #[test]
    fn update_outcome_contract_exposes_conflicts_and_skips() {
        let skipped = update_outcome_json(&update::UpdateOutcome::Skipped {
            reason: "no upstream".into(),
        });
        assert_eq!(
            skipped,
            json!({"status": "skipped", "reason": "no upstream"})
        );
        let conflicts = update_outcome_json(&update::UpdateOutcome::Operation(
            OperationOutcome::Conflicts {
                output: "conflict".into(),
                files: vec!["a.txt".into()],
                saved_changes_kept: true,
            },
        ));
        assert_eq!(conflicts["status"], "conflicts");
        assert_eq!(conflicts["files"], json!(["a.txt"]));
        assert_eq!(conflicts["savedChangesKept"], true);
    }

    /// `--root` comes from `rebaseRoot` / the dialog's `"root"` option; the
    /// `root` key stays the repository path and is never read as a boolean.
    #[tokio::test]
    async fn rebase_start_targets_the_reviewed_root_and_preserves_unselected_refs() {
        use test_support::{commit_all, git, write, Cleanup};
        let mut cleanup = Cleanup::new();
        for (update, conflict) in [(false, false), (true, false), (false, true)] {
            let state = crate::test_state();
            let a = cleanup.repo("start-rebase-a").canonicalize().unwrap();
            let b = cleanup.repo("start-rebase-b").canonicalize().unwrap();
            for (dir, text) in [(&a, "A upstream\n"), (&b, "B upstream\n")] {
                git(dir, &["checkout", "-qb", "feature"]);
                write(dir, "a.txt", "reviewed\n");
                commit_all(dir, "first");
                git(dir, &["branch", "sibling"]);
                write(dir, "later.txt", "later\n");
                commit_all(dir, "second");
                git(dir, &["checkout", "-q", "main"]);
                write(dir, if conflict { "a.txt" } else { "upstream.txt" }, text);
                commit_all(dir, "upstream");
                git(dir, &["checkout", "-q", "feature"]);
                git(
                    dir,
                    &[
                        "config",
                        "rebase.updateRefs",
                        if update { "false" } else { "true" },
                    ],
                );
                write(dir, "keep", "untracked\n");
                crate::handlers::app::open_repo(&state, dir.to_str().unwrap())
                    .await
                    .unwrap();
            }
            let snapshot = |dir: &Path| {
                (
                    git(dir, &["show-ref", "--head"]),
                    git(dir, &["ls-files", "--stage"]),
                    std::fs::read(dir.join("a.txt")).unwrap(),
                    std::fs::read(dir.join("keep")).unwrap(),
                )
            };
            let untouched = snapshot(&b);
            let before = snapshot(&a);
            let main = git(&a, &["rev-parse", "main"]);
            let sibling = git(&a, &["rev-parse", "sibling"]);
            let (target, props) = rebase_dialog_preview(&state, a.to_str().unwrap()).unwrap();
            let root = props["root"].as_str().unwrap();
            let upstream = props["refs"][root]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["label"] == "main")
                .unwrap()["value"]
                .as_str()
                .unwrap();
            assert_eq!(upstream, "refs/heads/main");
            let options = history::RebaseBranchOptions {
                update_refs: update,
                ..Default::default()
            };
            let wrong = json!({"root": b, "upstream": upstream});
            assert!(
                start_reviewed_rebase(&state, &target, &wrong, upstream, &options)
                    .await
                    .is_err()
            );
            assert_eq!(snapshot(&a), before);
            assert_eq!(snapshot(&b), untouched);
            let payload = json!({"root": root, "upstream": upstream});
            if !update && !conflict {
                write(&a, "a.txt", "unsaved\n");
                git(&a, &["config", "rebase.autoStash", "true"]);
                let reviewed = rebase_sources(&state, root, upstream, None, None)
                    .await
                    .unwrap();
                let dirty = snapshot(&a);
                let refusal = start_reviewed_rebase(&state, &target, &payload, upstream, &options)
                    .await
                    .unwrap();
                assert!(
                    matches!(refusal, OperationOutcome::LocalChanges { files, .. } if files == ["a.txt"])
                );
                assert_eq!(snapshot(&a), dirty);
                assert!(git(&a, &["stash", "list"]).is_empty());
                assert_eq!(snapshot(&b), untouched);
                git(&a, &["branch", "-f", "main", "main^"]);
                assert!(
                    rebase_sources(&state, root, upstream, None, None)
                        .await
                        .unwrap()
                        != reviewed
                );
                git(&a, &["branch", "-f", "main", main.trim()]);
                write(&a, "a.txt", "reviewed\n");
            }
            // A clean tip cannot prove that intermediate commits are safe.
            // The user first moves their untracked bytes outside this tree.
            let clean_but_untracked = snapshot(&a);
            let refused = start_reviewed_rebase(&state, &target, &payload, upstream, &options)
                .await
                .unwrap_err();
            assert!(refused.message.contains("untracked"));
            assert_eq!(snapshot(&a), clean_but_untracked);
            assert_eq!(snapshot(&b), untouched);
            let kept = cleanup.dir("before-replay").join("keep");
            std::fs::rename(a.join("keep"), &kept).unwrap();
            let outcome = start_reviewed_rebase(&state, &target, &payload, upstream, &options)
                .await
                .unwrap();
            assert_eq!(std::fs::read(&kept).unwrap(), before.3);
            assert!(!a.join("keep").exists());
            std::fs::rename(&kept, a.join("keep")).unwrap();
            if conflict {
                assert!(matches!(outcome, OperationOutcome::Conflicts { .. }));
                assert_eq!(git(&a, &["rev-parse", "HEAD"]), main);
                assert_eq!(git(&a, &["ls-files", "-u"]).lines().count(), 3);
                let (session, props) = dialog::prepare_conflicts_dialog(&state, root)
                    .await
                    .unwrap();
                assert_eq!(props["rows"][0]["root"], root);
                assert_eq!(props["rows"][0]["path"], "a.txt");
                dialog::end_conflict_dialog(&state, &session);
            } else {
                assert!(outcome.is_success(), "{}", outcome.output());
                assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "feature");
                assert_eq!(git(&a, &["rev-parse", "HEAD~2"]), main);
                assert_eq!(git(&a, &["show", "HEAD:upstream.txt"]), "A upstream\n");
                assert_eq!(git(&a, &["status", "--porcelain"]), "?? keep\n");
                assert_eq!(
                    git(&a, &["rev-parse", "sibling"]),
                    if update {
                        git(&a, &["rev-parse", "HEAD^"])
                    } else {
                        sibling
                    }
                );
            }
            assert_eq!(std::fs::read(a.join("keep")).unwrap(), before.3);
            assert_eq!(snapshot(&b), untouched);
        }
    }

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

    /// The wire code of a rejected remote name / URL is always `invalid`, and
    /// the URL may carry anything git accepts except control characters.
    #[test]
    fn remote_validation_reports_invalid_with_a_message() {
        let error = validate_remote("", "u").unwrap_err();
        assert_eq!(error.code, "invalid");
        assert_eq!(error.message, "Remote name cannot be empty");
        let error = validate_remote("origin", "\n").unwrap_err();
        assert_eq!(error.message, "Remote URL cannot be empty");
        for bad in ["a~b", "a^b", "a?b", "a*b", "a[b", "a\\b", "-x", "a\tb"] {
            let error = validate_remote(bad, "https://example.com/r.git").unwrap_err();
            assert_eq!(
                error.message, "Remote name contains illegal characters",
                "{bad:?}"
            );
        }
        // URLs: local paths and scp-like syntaxes are fine, control bytes are not.
        assert!(validate_remote("origin", "/tmp/bare.git").is_ok());
        assert!(validate_remote("origin", "git@example.com:team/r.git").is_ok());
        let error = validate_remote("origin", "https://example.com/r\n.git").unwrap_err();
        assert_eq!(error.message, "Remote URL contains illegal characters");
        assert!(validate_remote("origin", "--upload-pack=evil").is_err());
    }

    /// Only a failed operation rejects a dialog `submit`: conflicts are a
    /// normal outcome that the Conflicts dialog handles.
    #[test]
    fn only_failed_outcomes_reject_a_submit() {
        assert!(require_outcome_ok(&OperationOutcome::success()).is_ok());
        assert!(require_outcome_ok(&OperationOutcome::Stopped {
            output: "edit".into()
        })
        .is_ok());
        assert!(require_outcome_ok(&OperationOutcome::Conflicts {
            output: String::new(),
            files: vec!["a.rs".into()],
            saved_changes_kept: false,
        })
        .is_ok());

        let error = require_outcome_ok(&OperationOutcome::Error {
            output: "fatal: rejected".into(),
            error: rebased_core::error::GitError {
                repo_root: None,
                args: vec!["push".into()],
                exit_code: Some(1),
                stdout: String::new(),
                stderr: "fatal: rejected".into(),
                message: String::new(),
            },
        })
        .unwrap_err();
        assert_eq!(error.code, "invalid");
        // An empty git message falls back to the captured output.
        assert_eq!(error.message, "fatal: rejected");

        let error = require_outcome_ok(&OperationOutcome::LocalChanges {
            output: String::new(),
            files: vec!["a.rs".into()],
            untracked: false,
        })
        .unwrap_err();
        assert_eq!(error.message, "Local changes would be overwritten");
    }

    #[test]
    fn outcome_messages_fall_back_to_the_git_output() {
        assert_eq!(
            outcome_error_message(&OperationOutcome::Conflicts {
                output: "CONFLICT".into(),
                files: Vec::new(),
                saved_changes_kept: true,
            }),
            "The operation stopped with conflicts"
        );
        assert_eq!(
            outcome_error_message(&OperationOutcome::Success {
                output: "  nothing to do \n".into()
            }),
            "nothing to do"
        );
        assert_eq!(
            outcome_error_message(&OperationOutcome::Error {
                output: "stderr text".into(),
                error: rebased_core::error::GitError {
                    repo_root: None,
                    args: Vec::new(),
                    exit_code: None,
                    stdout: String::new(),
                    stderr: "stderr text".into(),
                    message: "  ".into(),
                },
            }),
            "stderr text"
        );
    }

    /// `ops.rebase` refuses to run without an upstream (unless `--root`), and
    /// an unopened repository is rejected before that.
    #[tokio::test]
    async fn rebase_params_are_validated_before_git_runs() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("ops-rebase-params");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();

        let error = match require_repo(&state, Some(root.clone())) {
            Ok(_) => panic!("an unopened repository must be rejected"),
            Err(error) => error,
        };
        assert_eq!(error.code, "notFound");

        state.repos.open(Path::new(&root)).await.unwrap();
        let (resolved, _repo) = require_repo(&state, Some(root.clone())).unwrap();
        assert_eq!(resolved, root);
        // The dialog's `root` option adds `--root`; the `root` key never does.
        assert!(RebaseFlags::from_params(&json!({ "root": root, "options": ["root"] })).root);
        assert!(!RebaseFlags::from_params(&json!({ "root": root })).root);
        test_support::assert_clean(&dir);
    }

    /// `ops.init`: a fresh repository is initialized and opened.
    #[tokio::test]
    async fn init_opens_the_initialized_repository() {
        let state = test_state();
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.dir("ops-init").join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.to_string_lossy().into_owned();

        let summary = init_repo(&state, json!({ "dir": path.clone() }))
            .await
            .unwrap();
        // The root is reported canonicalized (`/var` → `/private/var`).
        assert_eq!(summary["root"], root_of(&dir));
        assert_eq!(summary["name"], repo_name(&dir));
        // A fresh repository: no commits yet (HEAD is unborn).
        assert_eq!(summary["headShort"], Value::Null);
        assert!(!summary["activeBranch"].is_null());
        assert_eq!(summary["hasTrackedChanges"], false);
        assert_eq!(state.repos.repositories().len(), 1);
        assert!(dir.join(".git").is_dir());

        // A missing `dir` is an `invalid` request.
        let error = init_repo(&state, json!({})).await.unwrap_err();
        assert_eq!(error.code, "invalid");
        assert_eq!(error.message, "ops.init requires a dir");
    }

    /// `ops.clone` from a local bare repository (fully offline).
    #[tokio::test]
    async fn clone_opens_the_cloned_repository() {
        let mut cleanup = test_support::Cleanup::new();
        let source = cleanup.repo("ops-clone-source");
        test_support::write(&source, "b.txt", "second\n");
        test_support::commit_all(&source, "second");
        let base = cleanup.dir("ops-clone");
        let bare = base.join("origin.git");
        test_support::git(
            &base,
            &[
                "clone",
                "--bare",
                source.to_string_lossy().as_ref(),
                bare.to_string_lossy().as_ref(),
            ],
        );
        let target = base.join("checkout");
        let state = test_state();

        let summary = clone_repo(
            &state,
            json!({
                "url": bare.to_string_lossy(),
                "dir": target.to_string_lossy(),
            }),
        )
        .await
        .unwrap();
        let root = target
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(summary["root"], root);
        assert_eq!(summary["activeBranch"], "main");
        assert_eq!(
            std::fs::read_to_string(target.join("b.txt")).unwrap(),
            "second\n"
        );
        assert_eq!(state.store.list_open_repos().unwrap().len(), 1);

        // A missing `url` / `dir` is rejected before git runs.
        let error = clone_repo(&state, json!({ "dir": "/tmp/x" }))
            .await
            .unwrap_err();
        assert_eq!(error.message, "ops.clone requires a url");
        let error = clone_repo(&state, json!({ "url": "u" })).await.unwrap_err();
        assert_eq!(error.message, "ops.clone requires a dir");

        for bad in [
            json!({ "url": "--upload-pack=id", "dir": "/tmp/x" }),
            json!({ "url": "  -oProxyCommand=id", "dir": "/tmp/x" }),
            json!({ "url": "ext::sh -c id", "dir": "/tmp/x" }),
            json!({ "url": "EXT::sh -c id", "dir": "/tmp/x" }),
            json!({ "url": "  ext::sh -c id", "dir": "/tmp/x" }),
            json!({ "url": "https://example.com/a\0b.git", "dir": "/tmp/x" }),
            json!({ "url": "https://example.com/a\nb.git", "dir": "/tmp/x" }),
            json!({ "url": "https://example.com/a.git", "dir": "-target" }),
            json!({ "url": "https://example.com/a.git", "dir": "  -target" }),
            json!({ "url": "https://example.com/a.git", "dir": "/tmp/x\0y" }),
            json!({ "url": "https://example.com/a.git", "dir": "/tmp/x\ny" }),
            json!({ "url": "   ", "dir": "/tmp/x" }),
            json!({ "url": "https://example.com/a.git", "dir": "   " }),
        ] {
            let error = clone_repo(&state, bad.clone()).await.unwrap_err();
            assert_eq!(error.code, "invalid", "expected invalid for {bad}");
        }
    }

    #[tokio::test]
    async fn prune_removes_only_missing_worktrees_of_the_requested_repository() {
        use test_support::{git, write};

        let mut cleanup = test_support::Cleanup::new();
        let target = cleanup.repo("prune-target");
        let other = cleanup.repo("prune-other");
        let state = test_state();
        let listing = ["worktree", "list", "--porcelain"];
        let live = cleanup.dir("prune-live").join("sibling");
        git(
            &target,
            &["worktree", "add", "-b", "live", &live.to_string_lossy()],
        );
        write(&live, "a.txt", "staged\n");
        git(&live, &["add", "a.txt"]);
        write(&live, "a.txt", "working\n");
        for repo in [&target, &other] {
            let parent = cleanup.dir("prune-links");
            let missing = parent.join("missing");
            git(
                repo,
                &["worktree", "add", "-b", "gone", &missing.to_string_lossy()],
            );
            // Move the checkout outside Git so the record, but not its path, remains.
            std::fs::rename(&missing, parent.join("offline")).unwrap();
            assert!(git(repo, &listing).contains("branch refs/heads/gone\n"));
            state.repos.open(repo).await.unwrap().unwrap();
        }
        let other_before = git(&other, &listing);
        let branches = git(&target, &["show-ref", "--heads"]);

        worktrees_op(&state, json!({ "root": root_of(&target), "op": "prune" }))
            .await
            .unwrap();

        let remaining = git(&target, &listing);
        assert!(!remaining.contains("branch refs/heads/gone\n"));
        assert!(remaining.contains("branch refs/heads/live\n"));
        assert_eq!(git(&target, &["show-ref", "--heads"]), branches);
        assert_eq!(
            git(&live, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/live"
        );
        assert_eq!(git(&live, &["show", ":a.txt"]), "staged\n");
        assert_eq!(
            std::fs::read_to_string(live.join("a.txt")).unwrap(),
            "working\n"
        );
        assert_eq!(git(&other, &listing), other_before);
    }

    /// `ops.worktrees` list / create / lock / remove / prune over a real
    /// repository, plus the request validation of every op.
    #[tokio::test]
    async fn worktrees_ops_round_trip() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("ops-worktrees");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        state.repos.open(Path::new(&root)).await.unwrap();

        // list: the main worktree is reported.
        let list = worktrees_op(&state, json!({ "root": root, "op": "list" }))
            .await
            .unwrap();
        let entries = list.as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["branch"], "main");

        // create: a new worktree with its own branch.
        let wt = cleanup.dir("ops-worktrees-target").join("wt");
        let wt_path = wt.to_string_lossy().into_owned();
        let created = worktrees_op(
            &state,
            json!({ "root": root, "op": "create", "path": wt_path, "branch": "wt-branch" }),
        )
        .await
        .unwrap();
        assert_eq!(created["status"], "success");
        assert!(wt.is_dir());
        let list = worktrees_op(&state, json!({ "root": root, "op": "list" }))
            .await
            .unwrap();
        assert_eq!(list.as_array().unwrap().len(), 2);
        assert!(list
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["branch"] == "wt-branch"));

        // lock / unlock are visible in the list.
        worktrees_op(
            &state,
            json!({ "root": root, "op": "lock", "path": wt_path, "reason": "hd" }),
        )
        .await
        .unwrap();
        let list = worktrees_op(&state, json!({ "root": root, "op": "list" }))
            .await
            .unwrap();
        let locked = list
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["branch"] == "wt-branch")
            .cloned()
            .unwrap();
        assert_eq!(locked["locked"], "hd");
        worktrees_op(
            &state,
            json!({ "root": root, "op": "lock", "path": wt_path, "lock": false }),
        )
        .await
        .unwrap();

        // remove + prune.
        let removed = worktrees_op(
            &state,
            json!({ "root": root, "op": "remove", "path": wt_path, "force": true }),
        )
        .await
        .unwrap();
        assert_eq!(removed["status"], "success");
        assert!(!wt.exists());
        worktrees_op(&state, json!({ "root": root, "op": "prune" }))
            .await
            .unwrap();
        let list = worktrees_op(&state, json!({ "root": root, "op": "list" }))
            .await
            .unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1);

        // Request validation.
        for (params, message) in [
            (
                json!({ "root": root, "op": "create" }),
                "ops.worktrees.create requires a path",
            ),
            (
                json!({ "root": root, "op": "remove" }),
                "ops.worktrees.remove requires a path",
            ),
            (
                json!({ "root": root, "op": "lock" }),
                "ops.worktrees.lock requires a path",
            ),
        ] {
            let error = worktrees_op(&state, params).await.unwrap_err();
            assert_eq!(error.code, "invalid");
            assert_eq!(error.message, message);
        }
        let error = worktrees_op(&state, json!({ "root": root, "op": "nope" }))
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalid");
        assert!(error.message.contains("unknown op"));
        // A repository that is not open is refused up front.
        let error = worktrees_op(
            &state,
            json!({ "root": "/tmp/rebased-not-open", "op": "list" }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "notFound");
        test_support::assert_clean(&dir);
    }

    /// `ops.reset` / `ops.notFullyMerged` lists: real summaries with the repo
    /// name, unknown hashes dropped and option-like hashes refused.
    #[tokio::test]
    async fn commit_summaries_describe_the_selected_commits() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("ops-summaries");
        test_support::write(&dir, "b.txt", "second\n");
        test_support::commit_all(&dir, "second commit");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        state.repos.open(Path::new(&root)).await.unwrap();
        let hashes: Vec<String> = test_support::git(&dir, &["log", "--format=%H"])
            .lines()
            .map(str::to_string)
            .collect();

        let summaries = commit_summaries(&state, &root, &hashes[..1]).await.unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0]["subject"], "second commit");
        assert_eq!(summaries[0]["hash"], hashes[0].as_str());
        assert_eq!(summaries[0]["repo"], repo_name(&dir));
        assert!(summaries[0]["date"].as_i64().unwrap() > 0);

        // Both commits at once keep the requested order.
        let summaries = commit_summaries(&state, &root, &hashes).await.unwrap();
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[1]["subject"], "initial");

        // Nothing selected, nothing to describe.
        assert!(commit_summaries(&state, &root, &[])
            .await
            .unwrap()
            .is_empty());

        // An option-like hash never reaches git.
        let error = commit_summaries(&state, &root, &["--all".to_string()])
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalid");
        assert!(error.message.contains("not a valid revision or name"));
        test_support::assert_clean(&dir);
    }

    #[tokio::test]
    async fn pull_rejects_a_same_tip_branch_switch_and_a_moved_head_before_fetch() {
        use test_support::git;
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("pull-destination");
        let root = root_of(&dir);
        let bare = cleanup.dir("pull-incoming").join("origin.git");
        git(&dir, &["switch", "-c", "feature"]);
        test_support::write(&dir, "a.txt", "new");
        test_support::commit_all(&dir, "incoming");
        git(&dir, &["clone", "--bare", ".", bare.to_str().unwrap()]);
        git(&dir, &["switch", "main"]);
        git(&dir, &["remote", "add", "origin", bare.to_str().unwrap()]);
        let state = test_state();
        state.repos.open(&dir).await.unwrap();
        git(&dir, &["tag", "main"]);
        let (target, props) = pull_dialog_props(&state, &root).await.unwrap();
        assert_eq!(props["repos"][0]["branch"], "main");
        let payload = json!({ "root": root, "remote": "origin", "branch": "feature", "options": ["ff-only"] });
        let before = || {
            (
                git(&dir, &["symbolic-ref", "-q", "HEAD"]),
                git(&dir, &["show-ref", "--head"]),
                std::fs::read(dir.join(".git/index")).unwrap(),
                std::fs::read(dir.join("a.txt")).unwrap(),
                git(&bare, &["show-ref", "--head"]),
            )
        };
        for step in ["switch", "advance"] {
            if step == "switch" {
                git(&dir, &["switch", "-c", "same-tip"]);
            } else {
                git(&dir, &["switch", "main"]);
                git(&dir, &["merge", "--ff-only", "feature"]);
            }
            let snapshot = before();
            let error = submit_pull(&state, &target, &payload).await.unwrap_err();
            assert!(error.message.contains("Reopen"), "{step}");
            assert_eq!(before(), snapshot);
            assert!(!dir.join(".git/FETCH_HEAD").exists());
        }
        git(&dir, &["switch", "--detach"]);
        assert!(submit_pull(&state, &target, &payload).await.is_err());
        assert!(pull_dialog_props(&state, &root).await.is_err());
        assert!(!dir.join(".git/FETCH_HEAD").exists());
    }

    #[tokio::test]
    async fn pull_uses_the_exact_configured_remote_and_only_updates_the_chosen_clone() {
        use test_support::git;
        let mut cleanup = test_support::Cleanup::new();
        let seed = cleanup.repo("pull-seed");
        let base = cleanup.dir("pull-preview").canonicalize().unwrap();
        let a = base.join("a/project");
        let b = base.join("b/project");
        let alpha = base.join("alpha.git");
        let beta = base.join("beta.git");
        let initial = git(&seed, &["rev-parse", "HEAD"]);
        git(&seed, &["switch", "-c", "topic/nested"]);
        test_support::write(&seed, "a.txt", "team change");
        test_support::commit_all(&seed, "team");
        git(&seed, &["branch", "feature/review"]);
        git(&seed, &["clone", "--bare", ".", alpha.to_str().unwrap()]);
        test_support::write(&seed, "a.txt", "origin change");
        test_support::commit_all(&seed, "origin");
        let expected = git(&seed, &["rev-parse", "HEAD"]);
        git(&seed, &["clone", "--bare", ".", beta.to_str().unwrap()]);
        let state = test_state();
        for (dir, bare) in [(&a, &alpha), (&b, &beta)] {
            git(
                &base,
                &[
                    "clone",
                    "-b",
                    "main",
                    bare.to_str().unwrap(),
                    dir.to_str().unwrap(),
                ],
            );
            state.repos.open(dir).await.unwrap();
        }
        git(
            &b,
            &["remote", "add", "team/origin", alpha.to_str().unwrap()],
        );
        git(&b, &["fetch", "-q", "team/origin"]);
        git(
            &b,
            &[
                "branch",
                "--set-upstream-to=team/origin/feature/review",
                "main",
            ],
        );
        let root = root_of(&b);
        state.set_active_root(Some(root_of(&a)));
        let snapshot = |dir: &Path| {
            (
                git(dir, &["show-ref", "--head"]),
                std::fs::read(dir.join(".git/index")).unwrap(),
                std::fs::read(dir.join("a.txt")).unwrap(),
            )
        };
        let bares = || [&alpha, &beta].map(|repo| git(repo, &["show-ref", "--head"]));
        let before = (snapshot(&a), snapshot(&b), bares());
        let (target, props) = pull_dialog_props(&state, &root).await.unwrap();
        assert_eq!(props["root"], root);
        assert_eq!(props["defaultRemote"][&root], "team/origin");
        assert_eq!(props["defaultBranch"][&root], "feature/review");
        for name in ["origin", "team/origin"] {
            assert_eq!(
                props["remoteBranches"][&root][name],
                json!(["feature/review", "main", "topic/nested"])
            );
        }
        let payload = json!({ "root": root, "remote": "origin", "branch": "topic/nested", "options": ["ff-only"] });
        let mut wrong = payload.clone();
        wrong["root"] = json!(root_of(&a));
        assert!(submit_pull(&state, &target, &wrong).await.is_err());
        let mut stale = payload.clone();
        stale["remote"] = json!("gone");
        assert!(submit_pull(&state, &target, &stale)
            .await
            .unwrap_err()
            .message
            .contains("Pull remote changed"));
        assert_eq!((snapshot(&a), snapshot(&b), bares()), before);
        let result = submit_pull(&state, &target, &payload).await.unwrap();
        assert_eq!(result.before.as_deref(), Some(initial.trim()));
        assert_eq!(result.after.as_deref(), Some(expected.trim()));
        assert_eq!(git(&b, &["rev-parse", "refs/heads/main"]), expected);
        assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"origin change");
        test_support::assert_clean(&b);
        assert_eq!(snapshot(&a), before.0);
        assert_eq!(bares(), before.2);

        git(&b, &["config", "branch.main.remote", "gone"]);
        let (_, missing) = pull_dialog_props(&state, &root).await.unwrap();
        assert_eq!(missing["defaultRemote"][&root], "");
        git(&b, &["branch", "--unset-upstream", "main"]);
        let (_, fallback) = pull_dialog_props(&state, &root).await.unwrap();
        assert_eq!(fallback["defaultRemote"][&root], "origin");
        assert_eq!(fallback["defaultBranch"][&root], "main");
    }

    /// `ops.push` props: the remote list, the target branch and the commits
    /// the remote is missing.
    #[tokio::test]
    async fn push_dialog_props_describe_the_pushable_commits() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("ops-push-props");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let bare = cleanup.dir("ops-push-remote").join("origin.git");
        test_support::git(
            &dir,
            &["clone", "--bare", ".", bare.to_string_lossy().as_ref()],
        );
        test_support::git(
            &dir,
            &["remote", "add", "origin", bare.to_string_lossy().as_ref()],
        );
        test_support::git(&dir, &["push", "-q", "-u", "origin", "main"]);
        let state = test_state();
        let repo = state.repos.open(Path::new(&root)).await.unwrap().unwrap();

        let props = push_dialog_props(&state, &root, &repo.info())
            .await
            .unwrap();
        let row = &props["repos"][0];
        assert_eq!(row["remote"], "origin");
        assert_eq!(row["source"], "main");
        assert_eq!(row["target"], "main");
        assert_eq!(row["remotes"], json!(["origin"]));
        assert_eq!(row["hasUpstream"], true);
        assert_eq!(row["problem"], Value::Null);
        // Everything is already pushed: no commit to list, not a new branch.
        assert_eq!(row["commits"], json!([]));
        assert_eq!(row["isNew"], false);
        assert_eq!(row["remoteBranches"]["origin"], json!(["main"]));
        assert_eq!(props["forceAllowed"], true);

        // A local commit is reported as pushable.
        test_support::write(&dir, "b.txt", "second\n");
        test_support::commit_all(&dir, "second commit");
        let repo = state.repos.open(Path::new(&root)).await.unwrap().unwrap();
        let props = push_dialog_props(&state, &root, &repo.info())
            .await
            .unwrap();
        let commits = props["repos"][0]["commits"].as_array().unwrap();
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0]["subject"], "second commit");
        test_support::assert_clean(&dir);
    }

    #[tokio::test]
    async fn toolbar_previews_use_the_requested_root_and_cancel_without_changing_either_clone() {
        use test_support::git;

        let mut cleanup = test_support::Cleanup::new();
        let seed = cleanup.repo("toolbar-seed");
        let base = cleanup.dir("toolbar").canonicalize().unwrap();
        let bare = base.join("remote.git");
        let a = base.join("a/project");
        let b = base.join("b/project");
        git(&seed, &["clone", "--bare", ".", bare.to_str().unwrap()]);
        git(&bare, &["branch", "integration", "main"]);
        git(&base, &["clone", "remote.git", "a/project"]);
        git(
            &base,
            &["clone", "-o", "team/origin", "remote.git", "b/project"],
        );
        git(&b, &["branch", "-u", "team/origin/integration", "main"]);
        test_support::write(&a, "a.txt", "local changes in A\n");
        test_support::write(&b, "a.txt", "local changes in B\n");
        git(&b, &["add", "a.txt"]);

        let state = test_state();
        state.repos.open(&a).await.unwrap().unwrap();
        state.repos.open(&b).await.unwrap().unwrap();
        let a_root = a.to_string_lossy().into_owned();
        let b_root = b.to_string_lossy().into_owned();
        state.set_active_root(Some(a_root.clone()));
        let snapshot = || {
            (
                git(&a, &["show-ref", "--head"]),
                git(&b, &["show-ref", "--head"]),
                git(&bare, &["show-ref", "--head"]),
                git(&a, &["--no-optional-locks", "diff", "--binary"]),
                git(&b, &["--no-optional-locks", "diff", "--cached", "--binary"]),
                git(&a, &["--no-optional-locks", "status", "--porcelain=v1"]),
                git(&b, &["--no-optional-locks", "status", "--porcelain=v1"]),
                std::fs::read(a.join(".git/index")).unwrap(),
                std::fs::read(b.join(".git/index")).unwrap(),
            )
        };
        let before = snapshot();

        let (review, update) = update_project_preview(&state, &b_root).await.unwrap();
        let root = review.root;
        assert_eq!(root, b_root);
        assert_eq!(update["repos"], json!([b_root]));
        assert_eq!(update["canReset"], true);
        let push = push_dialog_props_for_branches(&state, &[(b_root.clone(), None)])
            .await
            .unwrap();
        assert_eq!(push["repos"].as_array().unwrap().len(), 1);
        let row = &push["repos"][0];
        assert_eq!(row["root"], b_root);
        assert_eq!(row["remote"], "team/origin");
        assert_eq!(row["source"], "main");
        assert_eq!(row["target"], "integration");

        let (_, merge) = merge_dialog_preview(&state, &b_root, None).unwrap();
        let (_, rebase) = rebase_dialog_preview(&state, &b_root).unwrap();
        for props in [&merge, &rebase] {
            assert_eq!(props["repos"].as_array().unwrap().len(), 1);
            assert_eq!(props["root"], b_root);
            assert_eq!(props["repos"][0]["branch"], "main");
        }
        assert!(rebase["initialUpstream"].is_null());
        for refs in [&merge["branches"], &rebase["refs"]] {
            assert!(refs.get(&a_root).is_none());
            let items = refs[&b_root].as_array().unwrap();
            assert!(items
                .iter()
                .any(|r| r["value"] == "refs/remotes/team/origin/integration"
                    && r["label"] == "team/origin/integration"));
            assert!(!items
                .iter()
                .any(|r| r["value"] == "refs/remotes/origin/main"));
        }
        for kind in ["ops.update", "ops.push", "ops.merge", "ops.rebase"] {
            let methods = dialog::submit_operation(|_| async { panic!("cancel must not submit") });
            let (id, result) = state.dialogs.open(kind, Some(methods));
            dialog::call_core(&state, &id, "cancel", Value::Null)
                .await
                .unwrap();
            assert_eq!(result.await.unwrap(), None);
            assert_eq!(state.active_root(), Some(a_root.clone()));
            assert_eq!(snapshot(), before);
        }
    }

    #[tokio::test]
    async fn push_dialog_uses_exact_configured_remote_and_target() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("ops-push-upstream-slash");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let bare = cleanup.dir("ops-push-remote-slash").join("remote.git");
        test_support::git(&dir, &["clone", "--bare", ".", bare.to_str().unwrap()]);
        test_support::git(
            &dir,
            &["remote", "add", "team/origin", bare.to_str().unwrap()],
        );
        test_support::git(
            &dir,
            &["push", "-q", "-u", "team/origin", "main:remote-branch"],
        );
        let state = test_state();
        let repo = state.repos.open(Path::new(&root)).await.unwrap().unwrap();
        let props = push_dialog_props(&state, &root, &repo.info())
            .await
            .unwrap();
        assert_eq!(props["repos"][0]["remote"], "team/origin");
        assert_eq!(props["repos"][0]["target"], "remote-branch");
    }

    #[tokio::test]
    async fn push_dialog_rejects_unavailable_configured_remote() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("ops-push-missing-upstream");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        test_support::git(&dir, &["remote", "add", "origin", "/tmp/unused-remote"]);
        test_support::git(&dir, &["config", "branch.main.remote", "missing"]);
        test_support::git(&dir, &["config", "branch.main.merge", "refs/heads/main"]);
        let state = test_state();
        let repo = state.repos.open(Path::new(&root)).await.unwrap().unwrap();
        let props = push_dialog_props(&state, &root, &repo.info())
            .await
            .unwrap();
        assert_eq!(props["repos"][0]["remote"], "");
        assert_eq!(
            props["repos"][0]["problem"],
            "The configured upstream remote is unavailable"
        );
    }

    #[tokio::test]
    async fn push_dialog_props_for_branches_targets_non_current_branch() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("ops-push-branch-override");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let bare = cleanup.dir("ops-push-branch-remote").join("origin.git");
        test_support::git(&dir, &["clone", "--bare", ".", bare.to_str().unwrap()]);
        test_support::git(&dir, &["remote", "add", "origin", bare.to_str().unwrap()]);
        test_support::git(&dir, &["push", "-q", "-u", "origin", "main"]);
        test_support::git(&dir, &["checkout", "-q", "-b", "topic"]);
        test_support::write(&dir, "topic.txt", "topic\n");
        test_support::commit_all(&dir, "topic commit");
        test_support::git(&dir, &["push", "-q", "-u", "origin", "topic:topic-remote"]);
        test_support::write(&dir, "topic2.txt", "topic2\n");
        test_support::commit_all(&dir, "unpushed topic commit");
        // Switch back to `main` so `topic` is non-current when Push… is invoked on it.
        test_support::git(&dir, &["checkout", "-q", "main"]);

        let state = test_state();
        state.repos.open(Path::new(&root)).await.unwrap();
        let props =
            push_dialog_props_for_branches(&state, &[(root.clone(), Some("topic".to_string()))])
                .await
                .unwrap();

        let row = &props["repos"][0];
        assert_eq!(row["source"], "topic");
        assert_eq!(row["remote"], "origin");
        assert_eq!(row["target"], "topic-remote");
        assert_eq!(row["hasUpstream"], true);
        let commits = row["commits"].as_array().unwrap();
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0]["subject"], "unpushed topic commit");
        test_support::assert_clean(&dir);
    }

    #[tokio::test]
    async fn commit_push_rejects_changed_branch_or_head() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("ops-push-commit-identity");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        let repo = state.repos.open(Path::new(&root)).await.unwrap().unwrap();
        let info = repo.info();
        let target = rebased_core::commit::service::CommitPushTarget {
            root,
            branch: info.branch.unwrap(),
            head: info.head_hash.unwrap(),
        };
        assert!(verify_commit_push_target(&state, &target).await.is_ok());
        test_support::git(&dir, &["checkout", "-q", "-b", "other"]);
        assert!(verify_commit_push_target(&state, &target).await.is_err());
        test_support::git(&dir, &["checkout", "-q", &target.branch]);
        test_support::write(&dir, "later.txt", "later\n");
        test_support::commit_all(&dir, "later");
        assert!(verify_commit_push_target(&state, &target).await.is_err());
    }

    #[tokio::test]
    async fn update_reset_preview_is_scoped_and_both_cancel_paths_preserve_dirty_clones() {
        use test_support::{commit_all, git, write};
        let mut cleanup = test_support::Cleanup::new();
        let seed = cleanup.repo("update-preview");
        git(&seed, &["checkout", "-qb", "integration"]);
        write(&seed, "remote-only.txt", "incoming\n");
        commit_all(&seed, "incoming");
        let upstream = git(&seed, &["rev-parse", "integration"]).trim().to_owned();
        git(&seed, &["checkout", "-q", "main"]);
        let base = cleanup.dir("update-cancel").canonicalize().unwrap();
        let bare = base.join("remote.git");
        git(&seed, &["clone", "--bare", ".", bare.to_str().unwrap()]);
        let a = base.join("a/project");
        let b = base.join("b/project");
        git(&base, &["clone", "remote.git", "a/project"]);
        git(&base, &["clone", "-o", "team", "remote.git", "b/project"]);
        git(&b, &["branch", "-u", "team/integration", "main"]);
        git(&b, &["config", "user.name", "Fixture"]);
        git(&b, &["config", "user.email", "fixture@example.com"]);
        write(&b, "local.txt", "only in B");
        commit_all(&b, "local in B");
        let local = git(&b, &["rev-parse", "HEAD"]).trim().to_owned();
        let state = test_state();
        for dir in [&a, &b] {
            write(dir, "a.txt", "staged");
            git(dir, &["add", "a.txt"]);
            write(dir, "a.txt", "unstaged");
            state.repos.open(dir).await.unwrap().unwrap();
        }
        state.set_active_root(Some(root_of(&a)));
        let snapshot = || {
            (
                git(&bare, &["show-ref", "--head"]),
                [&a, &b].map(|dir| {
                    (
                        git(dir, &["show-ref", "--head"]),
                        std::fs::read(dir.join(".git/config")).unwrap(),
                        std::fs::read(dir.join(".git/index")).unwrap(),
                        std::fs::read(dir.join("a.txt")).unwrap(),
                    )
                }),
            )
        };
        let before = snapshot();
        let (review, props) = update_project_preview(&state, &root_of(&b)).await.unwrap();
        let root = review.root;
        assert_eq!(props["repos"], json!([root_of(&b)]));
        assert_eq!(props["method"], "merge");
        assert_eq!(props["canReset"], true);
        for method in ["submit", "cancel"] {
            let confirmed = confirm_reset_to_remote_branch(&state, &root, |dialog_props| {
                let details = dialog_props["details"].as_str().unwrap();
                assert!(details.contains(&root));
                assert!(!details.contains(&root_of(&a)));
                assert!(details.contains("team/integration"));
                assert!(details.contains(&upstream));
                assert!(details.contains(&format!("{local} local in B")));
                assert_eq!(dialog_props["buttons"][1]["id"], "Cancel");
                async {
                    let (id, result) = state.dialogs.open("confirm", None);
                    let value = if method == "submit" {
                        json!({ "button": "Cancel", "checked": false })
                    } else {
                        Value::Null
                    };
                    dialog::call_core(&state, &id, method, value).await?;
                    Ok(result.await.unwrap())
                }
            })
            .await
            .unwrap();
            assert!(confirmed.is_none());
            assert_eq!(snapshot(), before);
        }
        // Upstream disappeared after opening Update. A missing preview is never approval.
        git(&b, &["branch", "--unset-upstream", "main"]);
        let missing = snapshot();
        let error = confirm_reset_to_remote_branch(&state, &root, |_| async {
            panic!("no confirmation can be offered for a missing target")
        })
        .await
        .unwrap_err();
        assert_eq!(
            error.message,
            "Cannot preview the upstream. Reset cancelled."
        );
        assert_eq!(snapshot(), missing);
    }

    #[tokio::test]
    async fn update_reset_only_applies_the_confirmed_clone_branch_and_upstream_tip() {
        use test_support::{commit_all, git, write};
        let mut cleanup = test_support::Cleanup::new();
        let seed = cleanup.repo("reset-reviewed");
        let old = git(&seed, &["rev-parse", "HEAD"]).trim().to_owned();
        git(&seed, &["branch", "same-tip"]);
        git(&seed, &["checkout", "-qb", "incoming"]);
        write(&seed, "a.txt", "fetched\n");
        commit_all(&seed, "advance");
        let incoming = git(&seed, &["rev-parse", "HEAD"]).trim().to_owned();
        git(&seed, &["checkout", "-q", "main"]);
        let base = cleanup.dir("reset-reviewed").canonicalize().unwrap();
        let a = base.join("a/project");
        let b = base.join("b/project");
        let remote = base.join("b.git");
        for name in ["a", "b"] {
            let bare = base.join(format!("{name}.git"));
            git(&seed, &["clone", "--bare", ".", bare.to_str().unwrap()]);
            git(
                &base,
                &["clone", bare.to_str().unwrap(), &format!("{name}/project")],
            );
        }
        git(&b, &["config", "user.name", "Fixture"]);
        git(&b, &["config", "user.email", "fixture@example.com"]);
        write(&b, "a.txt", "local B\n");
        commit_all(&b, "local B");
        git(&b, &["branch", "other"]);
        git(&b, &["branch", "-u", "origin/main", "other"]);
        write(&a, "a.txt", "dirty A");
        let state = test_state();
        state.repos.open(&a).await.unwrap().unwrap();
        state.repos.open(&b).await.unwrap().unwrap();
        state.set_active_root(Some(root_of(&a)));
        let root = root_of(&b);
        let snapshot = |dir: &Path| {
            (
                git(dir, &["symbolic-ref", "HEAD"]),
                git(dir, &["show-ref", "--heads"]),
                git(dir, &["ls-files", "--stage"]),
                std::fs::read(dir.join(".git/config")).unwrap(),
                std::fs::read(dir.join("a.txt")).unwrap(),
            )
        };
        let peer = || {
            (
                snapshot(&a),
                git(&a, &["show-ref"]),
                git(&base.join("a.git"), &["show-ref"]),
            )
        };
        let untouched = peer();
        let yes = || async { Ok(Some(json!({"button":"Reset","checked":false}))) };
        for change in ["branch", "tracking", "url", "head", "reopen", "fetch"] {
            let mut expected = None;
            let result = confirm_reset_to_remote_branch(&state, &root, |props| {
                let details = props["details"].as_str().unwrap();
                assert!(details.contains(&old));
                assert!(details.contains("local B"));
                match change {
                    "branch" => {
                        git(&b, &["checkout", "-q", "other"]);
                    }
                    "tracking" => {
                        git(&b, &["branch", "-u", "origin/same-tip"]);
                    }
                    "url" => {
                        git(
                            &b,
                            &[
                                "remote",
                                "set-url",
                                "origin",
                                base.join("a.git").to_str().unwrap(),
                            ],
                        );
                    }
                    "head" => {
                        git(&b, &["commit", "--allow-empty", "-qm", "later"]);
                    }
                    "reopen" => {
                        assert!(state.repos.close(&root));
                    }
                    "fetch" => {
                        git(&remote, &["update-ref", "refs/heads/main", &incoming]);
                        git(&remote, &["update-ref", "refs/heads/same-tip", &incoming]);
                    }
                    _ => unreachable!(),
                }
                expected = Some(snapshot(&b));
                async {
                    if change == "reopen" {
                        state.repos.open(&b).await.unwrap().unwrap();
                    }
                    yes().await
                }
            })
            .await;
            assert_eq!(
                snapshot(&b),
                expected.unwrap(),
                "{change} applied a different reset"
            );
            assert!(result.unwrap_err().message.contains("preview"), "{change}");
            assert_eq!(peer(), untouched);
            match change {
                "branch" => {
                    git(&b, &["checkout", "-q", "main"]);
                }
                "tracking" => {
                    git(&b, &["branch", "-u", "origin/main"]);
                }
                "url" => {
                    git(
                        &b,
                        &["remote", "set-url", "origin", remote.to_str().unwrap()],
                    );
                }
                _ => {}
            }
        }
        assert_eq!(git(&b, &["rev-parse", "origin/main"]).trim(), incoming);
        assert_eq!(git(&b, &["rev-parse", "origin/same-tip"]).trim(), old);
        let other = git(&b, &["rev-parse", "other"]);
        let local = git(&b, &["rev-parse", "HEAD"]).trim().to_owned();
        let result = confirm_reset_to_remote_branch(&state, &root, |props| {
            let details = props["details"].as_str().unwrap();
            assert!(details.contains(&incoming));
            assert!(details.contains(&local));
            yes()
        })
        .await
        .unwrap()
        .unwrap();
        assert!(result.outcome.is_success());
        assert_eq!(result.before, Some(local));
        assert_eq!(result.after, Some(incoming.clone()));
        assert_eq!(git(&b, &["rev-parse", "HEAD"]).trim(), incoming);
        assert_eq!(
            git(&b, &["rev-parse", "--symbolic-full-name", "@{upstream}"]).trim(),
            "refs/remotes/origin/main"
        );
        assert_eq!(git(&b, &["rev-parse", "other"]), other);
        assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"fetched\n");
        assert_eq!(git(&b, &["show", ":a.txt"]), "fetched\n");
        assert_eq!(peer(), untouched);

        // New edits made while the dialog was open must never be forced away.
        write(&b, "a.txt", "local commit\n");
        commit_all(&b, "local after reset");
        let mut dirty = None;
        let blocked = confirm_reset_to_remote_branch(&state, &root, |_| {
            write(&b, "a.txt", "new staged\n");
            git(&b, &["add", "a.txt"]);
            write(&b, "a.txt", "new unstaged\n");
            dirty = Some(snapshot(&b));
            yes()
        })
        .await
        .unwrap_err();
        assert!(!blocked.message.is_empty());
        assert_eq!(snapshot(&b), dirty.unwrap());
        assert_eq!(peer(), untouched);
    }

    #[tokio::test]
    async fn reset_confirm_details_lists_repo_upstream_recovery_and_local_commits() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("ops-reset-confirm");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let bare = cleanup.dir("ops-reset-remote").join("remote.git");
        test_support::git(&dir, &["clone", "--bare", ".", bare.to_str().unwrap()]);
        test_support::git(&dir, &["remote", "add", "origin", bare.to_str().unwrap()]);
        test_support::git(&dir, &["push", "-q", "-u", "origin", "main"]);
        test_support::write(&dir, "local.txt", "local-only\n");
        test_support::commit_all(&dir, "local-only-commit");

        let state = test_state();
        let repo = state.repos.open(Path::new(&root)).await.unwrap().unwrap();
        let preview = update::ResetPreview::read(&state.executor, repo.root())
            .await
            .unwrap();
        let (message, details) =
            reset_confirm_details(&state.executor, &root, &repo.info().name, &preview)
                .await
                .expect("reset details");
        assert!(message.contains("main"));
        assert!(message.contains("origin/main"));
        assert!(details.contains(&format!("Repository: {}", repo.info().name)));
        assert!(details.contains("Target upstream: origin/main"));
        assert!(details.contains("git reflog"));
        assert!(details.contains("local-only-commit"));
    }

    /// A repository without a remote explains the problem instead of opening
    /// an unusable Push dialog.
    #[tokio::test]
    async fn push_dialog_props_explain_a_missing_remote() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("ops-push-noremote");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        let repo = state.repos.open(Path::new(&root)).await.unwrap().unwrap();

        let props = push_dialog_props(&state, &root, &repo.info())
            .await
            .unwrap();
        let row = &props["repos"][0];
        assert_eq!(row["problem"], "The repository has no remote");
        assert_eq!(row["remote"], "");
        assert_eq!(row["remotes"], json!([]));
        assert_eq!(row["commits"], json!([]));
        assert_eq!(props["forceAllowed"], true);
        test_support::assert_clean(&dir);
    }

    #[tokio::test]
    async fn remotes_preview_uses_the_selected_clone_and_the_url_that_set_url_edits() {
        use test_support::git;
        let mut cleanup = test_support::Cleanup::new();
        let seed = cleanup.repo("remotes-seed");
        let base = cleanup.dir("remotes-preview").canonicalize().unwrap();
        let a = base.join("a/project");
        let b = base.join("b/project");
        let state = test_state();
        for (dir, url) in [(&a, "alpha.git"), (&b, "beta.git")] {
            let bare = base.join(url);
            git(&seed, &["clone", "--bare", ".", bare.to_str().unwrap()]);
            git(&base, &["clone", url, dir.to_str().unwrap()]);
            git(dir, &["tag", "topic"]);
            git(dir, &["branch", "topic"]);
            test_support::write(dir, "a.txt", url);
            git(dir, &["add", "a.txt"]);
            test_support::write(dir, "a.txt", "unstaged");
            state.repos.open(dir).await.unwrap().unwrap();
        }
        git(
            &b,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                base.join("alpha.git").to_str().unwrap(),
            ],
        );
        git(
            &a,
            &[
                "remote",
                "add",
                "alice",
                base.join("beta.git").to_str().unwrap(),
            ],
        );
        state.set_active_root(Some(root_of(&a)));
        let snapshot = || {
            [&a, &b].map(|dir| {
                (
                    git(dir, &["show-ref", "--head"]),
                    std::fs::read(dir.join(".git/config")).unwrap(),
                    std::fs::read(dir.join(".git/index")).unwrap(),
                    std::fs::read(dir.join("a.txt")).unwrap(),
                )
            })
        };
        let before = snapshot();
        let target = json!({ "root": root_of(&b), "remote": "origin", "edit": true });
        let props = remotes_dialog_props(&state, &target).await.unwrap();
        assert_eq!(props["initialRoot"], root_of(&b));
        assert_eq!(props["initialRemote"], "origin");
        assert_eq!(props["edit"], true);
        let rows = props["remotes"].as_array().unwrap();
        let origin = rows
            .iter()
            .find(|row| row["root"] == root_of(&b) && row["name"] == "origin")
            .unwrap();
        assert_eq!(origin["url"], base.join("beta.git").to_str().unwrap());
        for stale in [
            json!({ "root": root_of(&b), "remote": "alice", "edit": true }),
            json!({ "root": root_of(&b), "edit": true }),
            json!({ "root": root_of(&seed) }),
            json!({ "remote": "origin" }),
        ] {
            assert!(remotes_dialog_props(&state, &stale).await.is_err());
        }
        let manager = remotes_dialog_props(&state, &json!({ "root": root_of(&b) }))
            .await
            .unwrap();
        assert_eq!(manager["initialRoot"], root_of(&b));
        assert_eq!(manager["edit"], false);
        assert_eq!(state.active_root(), Some(root_of(&a)));
        assert_eq!(snapshot(), before);
        // Exercise only the local set-url path on the disposable second clone.
        let changed = base.join("beta  replacement.git");
        git(&seed, &["clone", "--bare", ".", changed.to_str().unwrap()]);
        edit_dialog_remote(&state, &json!({ "root": root_of(&b), "oldName": "origin", "name": "origin", "url": changed.to_str().unwrap() })).await.unwrap();
        let rows = remote_rows(&state).await.unwrap();
        let updated = rows
            .iter()
            .find(|row| row["root"] == root_of(&b) && row["name"] == "origin")
            .unwrap();
        assert_eq!(updated["url"], changed.to_str().unwrap());
        assert_eq!(
            git(&b, &["config", "--get", "remote.origin.pushurl"]).trim(),
            base.join("alpha.git").to_str().unwrap()
        );
        let after = snapshot();
        assert_eq!(after[0], before[0]);
        assert_eq!(after[1].0, before[1].0);
        assert_eq!(after[1].2, before[1].2);
        assert_eq!(after[1].3, before[1].3);
    }

    #[tokio::test]
    async fn remotes_write_refuses_replacement_collision_or_locked_config_without_partial_changes()
    {
        use test_support::git;
        for case in [
            "shared-old",
            "shared-new",
            "url",
            "tracking",
            "collision",
            "locked",
            "custom",
        ] {
            let f = PushPair::new().await;
            git(&f.b, &["remote", "rename", "team", "origin"]);
            if case.starts_with("shared-") {
                git(
                    &f.b,
                    &["remote", "add", "backup", f.bare_a.to_str().unwrap()],
                );
                let spec = if case == "shared-old" {
                    "+refs/heads/*:refs/remotes/origin/*"
                } else {
                    "refs/heads/main:refs/remotes/destination/main"
                };
                git(&f.b, &["config", "--add", "remote.backup.fetch", spec]);
            } else if case == "collision" {
                git(
                    &f.b,
                    &["update-ref", "refs/remotes/destination/main", "HEAD"],
                );
            } else if case == "custom" {
                git(
                    &f.b,
                    &[
                        "config",
                        "--add",
                        "remote.origin.fetch",
                        "+refs/heads/*:refs/remotes/backup/*",
                    ],
                );
                git(&f.b, &["update-ref", "refs/remotes/backup/main", "HEAD"]);
            }
            let root = root_of(&f.b);
            let mut review = RemoteReview::read(&f.state).await.unwrap();
            let props = remotes_dialog_props(&f.state, &json!({"root":root,"remote":"origin"}))
                .await
                .unwrap();
            assert_eq!(props["initialRoot"], root);
            assert_eq!(props["initialRemote"], "origin");
            match case {
                "url" => {
                    git(
                        &f.b,
                        &["remote", "set-url", "origin", f.bare_a.to_str().unwrap()],
                    );
                }
                "tracking" => {
                    git(&f.b, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
                }
                "locked" => test_support::write(&f.b, ".git/config.lock", "locked"),
                _ => {}
            }
            let before = (f.snapshot(), f.neighbors());
            let edit = json!({"root":root,"name":"destination","oldName":"origin","url":f.bare_b.to_str().unwrap()});
            assert!(
                review.apply(&f.state, "editRemote", &edit).await.is_err(),
                "{case}"
            );
            if !matches!(case, "collision" | "shared-new") {
                let remove = json!({"root":root,"name":"origin"});
                assert!(
                    review
                        .apply(&f.state, "removeRemote", &remove)
                        .await
                        .is_err(),
                    "{case}"
                );
            }
            assert_eq!(before, (f.snapshot(), f.neighbors()), "{case}");
        }
    }

    #[test]
    fn remotes_mapping_guards_only_positive_destinations() {
        let config = |spec: &str| RemoteState {
            config: format!("remote.backup.fetch\n{spec}\0remote.origin.fetch\nrefs/heads/main\0")
                .into_bytes(),
            tracking: String::new(),
        };
        for allowed in [
            "^refs/heads/private/*",
            "refs/heads/main",
            "refs/heads/main:",
            "+refs/heads/*:refs/remotes/origin-other/*",
        ] {
            assert!(
                config(allowed)
                    .verify_namespace("origin", Some("replacement"))
                    .is_ok(),
                "{allowed}"
            );
        }
        for shared in [
            "refs/heads/main:refs/remotes/origin/main",
            "+refs/heads/*:refs/remotes/rep*/feature",
            "refs/heads/*:refs/remotes/*",
        ] {
            assert!(
                config(shared)
                    .verify_namespace("origin", Some("replacement"))
                    .is_err(),
                "{shared}"
            );
        }
    }

    #[tokio::test]
    async fn remotes_dialog_edits_and_removes_only_the_selected_origin_without_fetch() {
        use test_support::{git, write};
        for rename in [false, true] {
            let f = PushPair::new().await;
            for repo in [&f.a, &f.b] {
                git(repo, &["remote", "rename", "team", "origin"]);
                git(repo, &["tag", "topic"]);
                git(repo, &["branch", "topic"]);
                write(repo, "local.txt", "staged");
                git(repo, &["add", "local.txt"]);
                write(repo, "local.txt", "working");
            }
            git(
                &f.b,
                &["remote", "add", "backup", f.bare_a.to_str().unwrap()],
            );
            git(&f.b, &["update-ref", "refs/remotes/backup/main", "HEAD"]);
            git(
                &f.b,
                &[
                    "config",
                    "remote.origin.pushurl",
                    f.bare_b.to_str().unwrap(),
                ],
            );
            let root = root_of(&f.b);
            let snapshot = || {
                (
                    std::fs::read(f.a.join(".git/config")).unwrap(),
                    git(&f.a, &["show-ref", "--head"]),
                    git(&f.bare_a, &["show-ref", "--head"]),
                    git(&f.bare_b, &["show-ref", "--head"]),
                    git(
                        &f.b,
                        &[
                            "rev-parse",
                            "HEAD",
                            "refs/heads/topic",
                            "refs/tags/topic",
                            "refs/remotes/backup/main",
                        ],
                    ),
                    git(&f.b, &["config", "--get-regexp", "^remote[.]backup[.]"]),
                    [&f.a, &f.b].map(|repo| {
                        (
                            git(repo, &["ls-files", "--stage"]),
                            std::fs::read(repo.join("local.txt")).unwrap(),
                        )
                    }),
                )
            };
            let unchanged = snapshot();
            let original = git(
                &f.b,
                &[
                    "rev-parse",
                    "refs/remotes/origin/main",
                    "refs/remotes/origin/release",
                ],
            );
            // C07.31: requesting Remove Remote in Log only opens the selected row.
            // Closing the manager before its explicit Remove sends no mutation.
            let before = f.snapshot();
            let config = std::fs::read(f.b.join(".git/config")).unwrap();
            let open = async || {
                let review = RemoteReview::read(&f.state).await.unwrap();
                let props = remotes_dialog_props(&f.state, &json!({"root":root,"remote":"origin"}))
                    .await
                    .unwrap();
                assert_eq!(props["initialRoot"], root);
                assert_eq!(props["initialRemote"], "origin");
                assert_eq!(props["edit"], false);
                assert!(props["remotes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["root"] == root
                        && row["name"] == "origin"
                        && row["url"] == f.bare_b.to_str().unwrap()));
                review
            };
            drop(open().await);
            assert_eq!(f.snapshot(), before);
            assert_eq!(std::fs::read(f.b.join(".git/config")).unwrap(), config);
            assert_eq!(snapshot(), unchanged);
            let mut review = open().await;
            let mut selected = "origin";
            if rename {
                let edit = json!({"root":root,"name":"destination","oldName":"origin","url":f.bare_a.to_str().unwrap()});
                let (_, rows) = review.apply(&f.state, "editRemote", &edit).await.unwrap();
                assert!(rows.iter().any(|row| row["root"] == root
                    && row["name"] == "destination"
                    && row["url"] == f.bare_a.to_str().unwrap()));
                assert!(!rows
                    .iter()
                    .any(|row| row["root"] == root && row["name"] == "origin"));
                assert_eq!(
                    git(
                        &f.b,
                        &[
                            "rev-parse",
                            "refs/remotes/destination/main",
                            "refs/remotes/destination/release"
                        ]
                    ),
                    original
                );
                assert_eq!(
                    git(&f.b, &["config", "--get", "branch.main.remote"]).trim(),
                    "destination"
                );
                assert_eq!(
                    git(&f.b, &["config", "--get", "remote.destination.pushurl"]).trim(),
                    f.bare_b.to_str().unwrap()
                );
                assert_eq!(snapshot(), unchanged);
                selected = "destination";
            }
            let (_, rows) = review
                .apply(
                    &f.state,
                    "removeRemote",
                    &json!({"root":root,"name":selected}),
                )
                .await
                .unwrap();
            assert_eq!(rows.len(), 2);
            assert!(rows
                .iter()
                .any(|row| row["root"] == root && row["name"] == "backup"));
            assert!(rows
                .iter()
                .any(|row| row["root"] == root_of(&f.a) && row["name"] == "origin"));
            let keys = git(&f.b, &["config", "--local", "--name-only", "--list"]);
            assert!(
                !keys.contains("remote.origin.")
                    && !keys.contains("remote.destination.")
                    && !keys.contains("branch.main.remote")
                    && !keys.contains("branch.main.merge"),
                "{keys}"
            );
            assert_eq!(
                git(
                    &f.b,
                    &["for-each-ref", "--format=%(refname)", "refs/remotes"]
                )
                .trim(),
                "refs/remotes/backup/main"
            );
            assert_eq!(snapshot(), unchanged);
            assert!(!f.b.join(".git/FETCH_HEAD").exists());
        }
    }

    #[tokio::test]
    async fn remotes_preview_uses_first_fetch_url_and_refuses_multi_url_edits() {
        use test_support::git;
        let mut cleanup = test_support::Cleanup::new();
        let repo = cleanup.repo("remotes-multiple");
        let root = root_of(&repo);
        let state = test_state();
        git(&repo, &["remote", "add", "origin", "/first URL.git"]);
        git(
            &repo,
            &["config", "--add", "remote.origin.url", "/second.git"],
        );
        git(
            &repo,
            &["config", "--add", "remote.origin.pushurl", "/push.git"],
        );
        state.repos.open(&repo).await.unwrap().unwrap();
        let before = std::fs::read(repo.join(".git/config")).unwrap();
        let rows = remote_rows(&state).await.unwrap();
        assert_eq!(rows[0]["root"], root);
        assert_eq!(rows[0]["url"], "/first URL.git");
        assert_eq!(rows[0]["multipleUrls"], true);
        let err = edit_dialog_remote(&state, &json!({ "root": root, "oldName": "origin", "name": "renamed", "url": "/replacement.git" })).await.unwrap_err();
        assert_eq!(err.message, "Editing requires one configured fetch URL");
        assert_eq!(
            git(&repo, &["config", "--get-all", "remote.origin.url"]),
            "/first URL.git\n/second.git\n"
        );
        assert_eq!(
            git(&repo, &["config", "--get", "remote.origin.pushurl"]),
            "/push.git\n"
        );
        assert_eq!(std::fs::read(repo.join(".git/config")).unwrap(), before);
    }

    /// `ops.remotes` rows and the remote branch names of one remote.
    #[tokio::test]
    async fn remote_rows_and_branch_names_follow_the_configuration() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("ops-remotes");
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let bare = cleanup.dir("ops-remotes-bare").join("origin.git");
        test_support::git(
            &dir,
            &["clone", "--bare", ".", bare.to_string_lossy().as_ref()],
        );
        test_support::git(
            &dir,
            &["remote", "add", "origin", bare.to_string_lossy().as_ref()],
        );
        test_support::git(&dir, &["push", "-q", "origin", "main"]);
        let state = test_state();
        state.repos.open(Path::new(&root)).await.unwrap();

        let rows = remote_rows(&state).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["name"], "origin");
        assert_eq!(rows[0]["root"], root);
        assert_eq!(rows[0]["repo"], repo_name(&dir));
        assert_eq!(rows[0]["url"], bare.to_string_lossy().as_ref());

        // Remote branches are reported without the remote prefix, without
        // HEAD and only for a known remote.
        assert_eq!(
            remote_branch_names(&state, &root, "origin").await.unwrap(),
            vec!["main"]
        );
        assert!(remote_branch_names(&state, &root, "nope")
            .await
            .unwrap()
            .is_empty());
        assert!(remote_branch_names(&state, &root, "")
            .await
            .unwrap()
            .is_empty());
        test_support::assert_clean(&dir);
    }

    /// Combo items of the merge / rebase dialogs: filtered by kind, sorted by
    /// label and with the excluded ref removed.
    #[tokio::test]
    async fn branch_items_filter_sort_and_exclude_refs() {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("ops-branch-items");
        test_support::git(&dir, &["branch", "feature"]);
        test_support::git(&dir, &["branch", "alpha"]);
        test_support::git(&dir, &["tag", "v1.0"]);
        let root = dir.canonicalize().unwrap().to_string_lossy().into_owned();
        let state = test_state();
        let repo = state.repos.open(Path::new(&root)).await.unwrap().unwrap();

        let locals = branch_items(&repo, &[rebased_types::RefType::Local], None);
        let names: Vec<&str> = locals.iter().filter_map(|i| i["value"].as_str()).collect();
        assert_eq!(
            names,
            vec!["refs/heads/alpha", "refs/heads/feature", "refs/heads/main"]
        );
        assert_eq!(locals[0]["label"], "alpha");
        assert!(locals.iter().all(|i| i["icon"] == "general/vcs"));

        let tags = branch_items(&repo, &[rebased_types::RefType::Tag], None);
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0]["value"], "refs/tags/v1.0");
        assert_eq!(tags[0]["label"], "v1.0");
        assert_eq!(tags[0]["icon"], "nodes/tag");

        // The current branch is excluded from the "merge into current" list.
        let without_main = branch_items(&repo, &[rebased_types::RefType::Local], Some("main"));
        assert!(!without_main.iter().any(|i| i["value"] == "refs/heads/main"));
        assert_eq!(without_main.len(), 2);
        test_support::assert_clean(&dir);
    }

    /// Canonical path of a temp directory (the host reports `/private/var`).
    fn root_of(dir: &Path) -> String {
        dir.canonicalize().unwrap().to_string_lossy().into_owned()
    }

    /// Repository name of a temp directory (its last path segment).
    fn repo_name(dir: &Path) -> String {
        dir.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn checkout_revision_preview_and_draft_validation_do_not_touch_either_index() {
        if !test_support::isolated(
            "handlers::ops::tests::checkout_revision_preview_and_draft_validation_do_not_touch_either_index",
        ) {
            return;
        }
        use test_support::{commit_all, git, write};
        let mut cleanup = test_support::Cleanup::new();
        let active = cleanup.repo("revision-active").canonicalize().unwrap();
        let selected = cleanup.repo("revision-selected").canonicalize().unwrap();
        let state = test_state();
        for dir in [&active, &selected] {
            git(dir, &["tag", "topic"]);
            write(dir, "a.txt", &repo_name(dir));
            commit_all(dir, "topic branch");
            git(dir, &["branch", "topic"]);
            write(dir, "a.txt", "new HEAD");
            commit_all(dir, "tip");
            write(dir, "a.txt", "staged draft");
            git(dir, &["add", "a.txt"]);
            write(dir, "a.txt", "different saved draft");
            state.repos.open(dir).await.unwrap().unwrap();
        }
        let root = root_of(&selected);
        state.set_active_root(Some(root_of(&active)));
        let snapshot = |dir: &Path| {
            (
                git(dir, &["show-ref", "--head"]),
                std::fs::read(dir.join(".git/HEAD")).unwrap(),
                std::fs::read(dir.join(".git/index")).unwrap(),
                std::fs::read(dir.join("a.txt")).unwrap(),
            )
        };
        let before = (snapshot(&active), snapshot(&selected));
        let (pin, props) = checkout_revision_preview(&state, &root).unwrap();
        let refs = props["refs"].as_array().unwrap();
        for name in ["refs/heads/topic", "refs/tags/topic"] {
            assert!(
                refs.iter()
                    .any(|r| r["value"] == name && r["label"] == name),
                "{refs:?}"
            );
        }
        assert_eq!(props["root"], root);
        assert_ne!(
            git(&selected, &["rev-parse", "refs/tags/topic"]),
            git(&selected, &["rev-parse", "refs/heads/topic"])
        );
        for (reference, command) in [
            ("refs/tags/topic", "refs/tags/topic"),
            ("refs/heads/topic", "topic"),
            ("main", "main"),
        ] {
            let expected = git(&selected, &["rev-parse", reference]).trim().to_string();
            let parsed = checkout_revision_input(&state, &pin, &json!({"ref":reference}))
                .await
                .unwrap();
            assert_eq!(parsed, (root.clone(), command.to_owned(), expected));
        }
        for draft in [
            "",
            "  ",
            "missing",
            "topic",
            "refs/heads/vanished",
            "--force",
        ] {
            assert!(
                checkout_revision_input(&state, &pin, &json!({"ref":draft}))
                    .await
                    .is_err(),
                "{draft:?}"
            );
        }
        assert!(
            checkout_revision_input(&state, &pin, &json!({"root":active,"ref":"main"}))
                .await
                .is_err()
        );
        assert_eq!((snapshot(&active), snapshot(&selected)), before);
    }

    #[tokio::test]
    async fn checkout_revision_honors_exact_clean_target_and_keeps_dirty_cancel_and_force_refusal_readonly(
    ) {
        use test_support::{commit_all, git, isolated, write, Cleanup};
        if !isolated("handlers::ops::tests::checkout_revision_honors_exact_clean_target_and_keeps_dirty_cancel_and_force_refusal_readonly") {
            return;
        }
        const BLOCKED: &str = "nested/blocked.txt";
        const NEIGHBOR: &str = "separate.txt";
        const UNTRACKED: &str = "local-note.txt";
        let mut cleanup = Cleanup::new();
        let parent = cleanup.dir("checkout-revision-audit");
        let mut repos = Vec::new();
        let state = test_state();
        for identity in ["A", "B"] {
            let root = parent.join(identity).join("project");
            std::fs::create_dir_all(&root).unwrap();
            git(&root, &["init", "-b", "main", "--template="]);
            write(&root, BLOCKED, &format!("{identity} at old tag"));
            write(&root, NEIGHBOR, &format!("{identity} unrelated"));
            commit_all(&root, "tag commit");
            git(&root, &["tag", "-a", "-m", "same name", "topic"]);
            write(&root, BLOCKED, &format!("{identity} at target branch"));
            commit_all(&root, "branch commit");
            git(&root, &["branch", "topic"]);
            write(&root, BLOCKED, &format!("{identity} at current HEAD"));
            commit_all(&root, "current");
            write(&root, NEIGHBOR, "existing fixture stash");
            git(
                &root,
                &[
                    "stash",
                    "push",
                    "-m",
                    "existing fixture stash",
                    "--",
                    NEIGHBOR,
                ],
            );
            state.repos.open(&root).await.unwrap().unwrap();
            repos.push(root.canonicalize().unwrap());
        }
        let [a, b] = repos.as_slice() else {
            unreachable!()
        };
        let root = root_of(b);
        state.set_active_root(Some(root_of(a)));
        let pointer = |dir: &Path| git(dir, &["rev-parse", "HEAD"]).trim().to_owned();
        let snapshot = |dir: &Path| {
            (
                git(dir, &["show-ref", "--head"]),
                std::fs::read(dir.join(".git/HEAD")).unwrap(),
                std::fs::read(dir.join(".git/index")).unwrap(),
                [BLOCKED, NEIGHBOR, UNTRACKED].map(|path| std::fs::read(dir.join(path)).ok()),
                git(dir, &["stash", "list", "--format=%H"]),
            )
        };
        let a_before = snapshot(a);
        let first = pointer(b);
        for (selector, exact, branch, text) in [
            (
                "refs/heads/topic",
                "refs/heads/topic",
                true,
                "B at target branch",
            ),
            (
                "refs/tags/topic",
                "refs/tags/topic^{commit}",
                false,
                "B at old tag",
            ),
        ] {
            let repo = state.repos.get(&root).unwrap();
            repo.load_info().await.unwrap();
            let (review, props) = checkout_revision_preview(&state, &root).unwrap();
            assert_eq!(props["root"], root);
            let reviewed = checkout_revision_input(&state, &review, &json!({"ref":selector}))
                .await
                .unwrap();
            let expected = git(b, &["rev-parse", exact]).trim().to_owned();
            assert_eq!(reviewed.2, expected);
            assert_ne!(expected, first);
            assert!(
                checkout_reviewed_revision(&state, &reviewed, SmartPolicy::Fail)
                    .await
                    .unwrap()
                    .is_success()
            );
            assert_eq!(pointer(b), expected);
            let head = std::fs::read_to_string(b.join(".git/HEAD")).unwrap();
            if branch {
                assert_eq!(head.trim(), "ref: refs/heads/topic");
            } else {
                assert_eq!(head.trim(), expected);
            }
            assert_eq!(std::fs::read_to_string(b.join(BLOCKED)).unwrap(), text);
            assert_eq!(
                std::fs::read_to_string(b.join(NEIGHBOR)).unwrap(),
                "B unrelated"
            );
            assert_eq!(snapshot(a), a_before);
            git(b, &["switch", "main"]);
        }

        write(b, BLOCKED, "B staged blocker");
        git(b, &["add", "--", BLOCKED]);
        write(b, BLOCKED, "B unstaged blocker");
        write(b, NEIGHBOR, "B unrelated unstaged text");
        write(b, UNTRACKED, "B untracked note");
        let b_before = snapshot(b);
        let repo = state.repos.get(&root).unwrap();
        repo.load_info().await.unwrap();
        let (pin, _) = checkout_revision_preview(&state, &root).unwrap();
        let option = json!({"ref":"refs/tags/topic"});
        let reviewed = checkout_revision_input(&state, &pin, &option)
            .await
            .unwrap();
        assert!(
            checkout_revision_input(&state, &pin, &json!({"root":a,"ref":"refs/tags/topic"}))
                .await
                .is_err()
        );
        let refused = checkout_reviewed_revision(&state, &reviewed, SmartPolicy::Fail)
            .await
            .unwrap();
        let props = smart_operation_props(&root, "checkout", &refused, Some(&reviewed.2)).unwrap();
        assert_eq!(props["files"], json!([BLOCKED]));
        assert_eq!(props["root"], root);
        assert_eq!(props["revision"], reviewed.2);
        assert_eq!(props["untracked"], false);
        for cancel in [
            None,
            Some(json!({"button":"dont"})),
            Some(json!({"button":"cancel"})),
        ] {
            assert!(smart_operation_choice("checkout", cancel.as_ref())
                .unwrap()
                .is_none());
            assert_eq!(snapshot(b), b_before);
            assert_eq!(snapshot(a), a_before);
        }
        let forged = json!({"button":"force"});
        let err = smart_operation_choice("checkout", Some(&forged)).unwrap_err();
        assert!(err.message.contains("outside this list"));
        assert!(
            checkout_reviewed_revision(&state, &reviewed, SmartPolicy::Force)
                .await
                .is_err()
        );
        assert!(matches!(
            smart_operation_choice("checkout", Some(&json!({"button":"smart"}))).unwrap(),
            Some(SmartPolicy::Smart)
        ));
        assert_eq!(snapshot(b), b_before);
        assert_eq!(snapshot(a), a_before);
    }

    #[tokio::test]
    async fn checkout_revision_keeps_ignored_files_on_first_attempt_and_smart_retry() {
        use test_support::{commit_all, git, isolated, write, Cleanup};
        if !isolated("handlers::ops::tests::checkout_revision_keeps_ignored_files_on_first_attempt_and_smart_retry") {
            return;
        }
        const LOCAL: &str = "cache/local.txt";
        const OTHER: &str = "cache/other.txt";
        let mut cleanup = Cleanup::new();
        let fixture = |cleanup: &mut Cleanup, identity: &str| {
            let root = cleanup.repo(identity).canonicalize().unwrap();
            write(&root, ".gitignore", "cache/\n");
            commit_all(&root, "ignore local cache");
            git(&root, &["switch", "-c", "incoming"]);
            write(&root, LOCAL, &format!("{identity} tracked by target"));
            git(&root, &["add", "-f", "--", LOCAL]);
            write(&root, "a.txt", &format!("{identity} target"));
            commit_all(&root, "incoming");
            git(&root, &["tag", "-a", "-m", "target", "topic"]);
            git(&root, &["switch", "main"]);
            git(&root, &["branch", "topic"]);
            write(&root, LOCAL, &format!("{identity} local-only"));
            write(&root, OTHER, &format!("{identity} unrelated"));
            root
        };
        let a = fixture(&mut cleanup, "peer");
        let b = fixture(&mut cleanup, "selected");
        write(&a, "a.txt", "peer staged");
        git(&a, &["add", "a.txt"]);
        write(&a, "a.txt", "peer worktree");
        let state = test_state();
        for repo in [&a, &b] {
            state.repos.open(repo).await.unwrap().unwrap();
        }
        state.set_active_root(Some(root_of(&a)));
        let snapshot = |dir: &Path| {
            (
                git(dir, &["show-ref", "--head"]),
                [".git/HEAD", ".git/index", "a.txt", LOCAL, OTHER]
                    .map(|name| std::fs::read(dir.join(name)).unwrap()),
            )
        };
        let peer = snapshot(&a);
        let before = snapshot(&b);
        let root = root_of(&b);
        let (pin, _) = checkout_revision_preview(&state, &root).unwrap();
        let payload = json!({"ref":"refs/tags/topic"});
        let target = checkout_revision_input(&state, &pin, &payload)
            .await
            .unwrap();
        let tip = git(&b, &["rev-parse", "refs/tags/topic^{commit}"])
            .trim()
            .to_owned();
        assert_eq!(target.2, tip);
        let result = checkout_reviewed_revision(&state, &target, SmartPolicy::Fail)
            .await
            .unwrap();
        assert!(
            !result.is_success(),
            "ignored file was replaced by {:?}",
            std::fs::read_to_string(b.join(LOCAL))
        );
        let blocked = smart_operation_props(&root, "checkout", &result, Some(&tip)).unwrap();
        assert_eq!(blocked["files"], json!([LOCAL]));
        assert_eq!(blocked["untracked"], true);
        assert_eq!(snapshot(&b), before);
        assert_eq!(snapshot(&a), peer);

        // Real Smart retry: stash -u saves the tracked blocker but leaves ignored local files.
        write(&b, "a.txt", "selected local changes");
        let index = git(&b, &["ls-files", "--stage"]);
        let error = checkout_reviewed_revision(&state, &target, SmartPolicy::Smart)
            .await
            .unwrap_err();
        let checkpoint = git(&b, &["rev-parse", "refs/stash"]);
        assert!(
            error.message.contains(LOCAL) && error.message.contains(checkpoint.trim()),
            "{error:?}"
        );
        assert_eq!(git(&b, &["symbolic-ref", "HEAD"]).trim(), "refs/heads/main");
        assert_eq!(
            git(&b, &["rev-parse", "HEAD"]),
            git(&b, &["rev-parse", "refs/heads/topic"])
        );
        assert_eq!(git(&b, &["ls-files", "--stage"]), index);
        assert_eq!(
            std::fs::read(b.join("a.txt")).unwrap(),
            b"selected local changes"
        );
        assert_eq!(
            std::fs::read(b.join(LOCAL)).unwrap(),
            b"selected local-only"
        );
        assert_eq!(std::fs::read(b.join(OTHER)).unwrap(), b"selected unrelated");
        assert_eq!(
            git(&b, &["show", "refs/stash:a.txt"]),
            "selected local changes"
        );
        assert_eq!(snapshot(&a), peer);

        // Move aside the colliding fixture. An unrelated ignored file is fine.
        std::fs::rename(b.join(LOCAL), b.join("cache/aside.txt")).unwrap();
        write(&b, "a.txt", "hello\n");
        let target = checkout_revision_input(&state, &pin, &payload)
            .await
            .unwrap();
        let result = checkout_reviewed_revision(&state, &target, SmartPolicy::Fail)
            .await
            .unwrap();
        assert!(result.is_success(), "{result:?}");
        assert_eq!(
            std::fs::read_to_string(b.join(".git/HEAD")).unwrap().trim(),
            tip
        );
        assert_eq!(
            std::fs::read(b.join(LOCAL)).unwrap(),
            b"selected tracked by target"
        );
        assert_eq!(
            std::fs::read(b.join("cache/aside.txt")).unwrap(),
            b"selected local-only"
        );
        assert_eq!(std::fs::read(b.join(OTHER)).unwrap(), b"selected unrelated");
        assert_eq!(snapshot(&a), peer);
    }

    #[tokio::test]
    async fn checkout_smart_preserves_preexisting_stash_and_reports_recovery_in_the_chosen_root() {
        use test_support::{commit_all, git, isolated, write, Cleanup};
        if !isolated("handlers::ops::tests::checkout_smart_preserves_preexisting_stash_and_reports_recovery_in_the_chosen_root") {
            return;
        }
        const FILE: &str = "nested/blocked.txt";
        let mut cleanup = Cleanup::new();
        let a = cleanup.repo("smart-neighbor");
        git(&a, &["branch", "topic"]);
        write(&a, "a.txt", "A stash");
        git(&a, &["stash", "push", "-m", "existing A"]);
        write(&a, "a.txt", "A staged");
        git(&a, &["add", "a.txt"]);
        write(&a, "a.txt", "A unstaged");
        let snapshot = |dir: &Path| {
            (
                git(dir, &["show-ref", "--head"]),
                git(dir, &["stash", "list", "--format=%H"]),
                std::fs::read(dir.join(".git/HEAD")).unwrap(),
                std::fs::read(dir.join(".git/index")).unwrap(),
                ["a.txt", FILE, "note"].map(|path| std::fs::read(dir.join(path)).ok()),
            )
        };
        let a_before = snapshot(&a);
        for case in ["restored", "conflict", "index failure"] {
            let b = cleanup.repo("smart-target");
            let base = "base\n1\n2\n3\n4\n5\n6\n7\nlast\n";
            let incoming = base.replace("base", "target");
            write(&b, FILE, base);
            commit_all(&b, "common");
            let old = git(&b, &["rev-parse", "HEAD"]);
            git(&b, &["switch", "-c", "topic"]);
            write(&b, FILE, &incoming);
            commit_all(&b, "topic");
            let oid = git(&b, &["rev-parse", "HEAD"]);
            git(&b, &["switch", "main"]);
            write(&b, "a.txt", "B prior stash");
            git(&b, &["stash", "push", "-m", "existing B"]);
            let prior = git(&b, &["rev-parse", "refs/stash"]);
            let edited = if case == "restored" {
                base.replace("last", "edited")
            } else {
                base.replace("base", "edited")
            };
            write(&b, FILE, &edited);
            if case == "index failure" {
                git(&b, &["add", FILE]);
            }
            if case == "restored" {
                write(&b, "a.txt", "B staged");
                git(&b, &["add", "a.txt"]);
                write(&b, "a.txt", "B unstaged");
            }
            write(&b, "note", "B untracked");
            let state = test_state();
            state.repos.open(&a).await.unwrap().unwrap();
            state.repos.open(&b).await.unwrap().unwrap();
            state.set_active_root(Some(root_of(&a)));
            let root = root_of(&b);
            let (pin, _) = checkout_revision_preview(&state, &root).unwrap();
            let payload = json!({"ref":"refs/heads/topic"});
            let reviewed = checkout_revision_input(&state, &pin, &payload)
                .await
                .unwrap();
            let before = snapshot(&b);
            let blocked = checkout_reviewed_revision(&state, &reviewed, SmartPolicy::Fail)
                .await
                .unwrap();
            let props =
                smart_operation_props(&root, "checkout", &blocked, Some(&reviewed.2)).unwrap();
            assert_eq!(props["root"], root);
            assert_eq!(props["revision"], oid.trim());
            assert_eq!(props["files"], json!([FILE]));
            assert_eq!(props["untracked"], false);
            assert_eq!(snapshot(&b), before);

            let choice = smart_operation_choice("checkout", Some(&json!({"button":"smart"})))
                .unwrap()
                .unwrap();
            assert_eq!(
                checkout_revision_input(&state, &pin, &payload)
                    .await
                    .unwrap(),
                reviewed
            );
            let result = checkout_reviewed_revision(&state, &reviewed, choice).await;
            assert_eq!(git(&b, &["rev-parse", "HEAD"]), oid);
            assert_eq!(
                git(&b, &["symbolic-ref", "HEAD"]).trim(),
                "refs/heads/topic"
            );
            assert_eq!(git(&b, &["rev-parse", "main"]), old);
            let own = git(&b, &["rev-parse", "refs/stash"]).trim().to_owned();
            assert_ne!(own, prior.trim());
            assert_eq!(
                git(&b, &["stash", "list", "--format=%H"]),
                format!("{own}\n{prior}")
            );
            assert_eq!(
                git(&b, &["show", &format!("{}:a.txt", prior.trim())]),
                "B prior stash"
            );
            assert_eq!(git(&b, &["show", &format!("{own}:{FILE}")]), edited);
            assert_eq!(git(&b, &["show", &format!("{own}^3:note")]), "B untracked");
            let commands = state.executor.console_history();
            assert_eq!(
                commands
                    .iter()
                    .filter(|c| c.text.contains(" stash apply "))
                    .count(),
                1
            );
            assert!(commands
                .iter()
                .any(|c| c.text.contains(&format!("stash apply --index {own}"))));
            assert!(!commands
                .iter()
                .any(|c| c.text.contains(" stash drop ") || c.text.contains(" stash pop ")));
            match case {
                "restored" => {
                    let value = result.unwrap();
                    assert!(value.is_success(), "{value:?}");
                    assert!(value
                        .output()
                        .contains(&format!("Recovery stash {own} retained")));
                    assert_eq!(
                        std::fs::read_to_string(b.join(FILE)).unwrap(),
                        incoming.replace("last", "edited")
                    );
                    assert_eq!(git(&b, &["show", &format!(":{FILE}")]), incoming);
                    assert_eq!(git(&b, &["show", ":a.txt"]), "B staged");
                    assert_eq!(std::fs::read(b.join("a.txt")).unwrap(), b"B unstaged");
                    assert_eq!(std::fs::read(b.join("note")).unwrap(), b"B untracked");
                }
                "conflict" => {
                    let value = outcome_json(&result.unwrap());
                    assert_eq!(value["status"], "conflicts");
                    assert_eq!(value["savedChangesKept"], true);
                    assert_eq!(value["files"], json!([FILE]));
                    assert!(value["output"].as_str().unwrap().contains(&own));
                    assert_eq!(git(&b, &["show", &format!(":2:{FILE}")]), incoming);
                    assert_eq!(git(&b, &["show", &format!(":3:{FILE}")]), edited);
                }
                _ => {
                    let err = result.unwrap_err();
                    assert!(
                        err.message.contains(&own)
                            && err.message.contains("No automatic drop or retry"),
                        "{}",
                        err.message
                    );
                    assert_eq!(git(&b, &["show", &format!(":{FILE}")]), incoming);
                    assert_eq!(std::fs::read_to_string(b.join(FILE)).unwrap(), incoming);
                    assert_eq!(git(&b, &["show", &format!("{own}^2:{FILE}")]), edited);
                }
            }
            assert_eq!(snapshot(&a), a_before);
        }
    }

    #[tokio::test]
    async fn history_dialog_unique_picker_values_cannot_rebind_to_another_namespace() {
        use test_support::{commit_all, git, write};
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("history-ref-replacement");
        let root = root_of(&dir);
        git(&dir, &["branch", "was-branch"]);
        git(&dir, &["tag", "was-tag"]);
        write(&dir, "new.txt", "later\n");
        commit_all(&dir, "newer");
        let state = test_state();
        state.repos.open(&dir).await.unwrap().unwrap();
        let (_, merge) = merge_dialog_preview(&state, &root, Some("was-branch".into())).unwrap();
        let (_, rebase) = rebase_dialog_preview(&state, &root).unwrap();
        let selected = |items: &Value, name: &str| {
            items
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row.get("label").unwrap_or(&row["value"]) == name)
                .unwrap()["value"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let branch = selected(&merge["branches"][&root], "was-branch");
        let tag = selected(&rebase["refs"][&root], "was-tag");
        let local = selected(&rebase["locals"][&root], "was-branch");
        git(&dir, &["branch", "-d", "was-branch"]);
        git(&dir, &["tag", "was-branch"]);
        git(&dir, &["tag", "-d", "was-tag"]);
        git(&dir, &["branch", "was-tag"]);
        let before = git(&dir, &["show-ref", "--head"]);
        for value in [
            &branch[..],
            &tag[..],
            merge["initialBranch"].as_str().unwrap(),
        ] {
            assert!(
                validate_history_revision(&state, &root, value, "The selected ref")
                    .await
                    .is_err(),
                "{value} rebound"
            );
        }
        assert!(history_switch_branch(&state, &root, &local).await.is_err());
        assert_eq!(branch, "refs/heads/was-branch");
        assert_eq!(tag, "refs/tags/was-tag");
        assert_eq!(merge["initialBranch"], branch);
        assert_eq!(local, branch);
        // A newly typed, currently unique shorthand still works.
        validate_history_revision(&state, &root, "was-tag", "The merge branch")
            .await
            .unwrap();
        assert_eq!(git(&dir, &["show-ref", "--head"]), before);
    }

    #[tokio::test]
    async fn history_dialog_disambiguates_same_named_refs_and_switches_only_local_branches() {
        use test_support::{commit_all, git, write};
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("history-refs");
        let root = root_of(&dir);
        git(&dir, &["tag", "topic"]);
        git(&dir, &["tag", "source"]);
        git(&dir, &["tag", "only-tag"]);
        git(&dir, &["tag", "refs/heads/vanished"]);
        git(&dir, &["checkout", "-qb", "topic"]);
        write(&dir, "onto", "branch not tag\n");
        commit_all(&dir, "topic tip");
        let topic = git(&dir, &["rev-parse", "refs/heads/topic"]);
        let tag = git(&dir, &["rev-parse", "refs/tags/topic"]);
        assert_ne!(topic, tag);
        git(&dir, &["checkout", "-qb", "source", "main"]);
        write(&dir, "mine", "replay me\n");
        commit_all(&dir, "one local change");
        git(&dir, &["checkout", "-q", "main"]);
        git(&dir, &["config", "core.warnAmbiguousRefs", "false"]);
        let state = test_state();
        state.repos.open(&dir).await.unwrap().unwrap();
        let (_, merge) = merge_dialog_preview(&state, &root, None).unwrap();
        let (target, rebase) = rebase_dialog_preview(&state, &root).unwrap();
        let has = |items: &Value, value: &str| {
            items
                .as_array()
                .unwrap()
                .iter()
                .any(|it| it["value"] == value)
        };
        for items in [
            &merge["branches"][&root],
            &rebase["refs"][&root],
            &rebase["locals"][&root],
        ] {
            assert!(has(items, "refs/heads/topic"), "{items}");
            assert!(!has(items, "topic"));
        }
        assert!(!has(&merge["branches"][&root], "refs/tags/topic"));
        assert!(has(&rebase["refs"][&root], "refs/tags/topic"));
        assert!(has(&rebase["refs"][&root], "refs/heads/main"));
        let before = git(&dir, &["show-ref", "--head"]);
        assert!(validate_history_revision(
            &state,
            &root,
            "refs/heads/vanished",
            "The merge branch"
        )
        .await
        .is_err());
        for context in ["The merge branch", "The rebase upstream", "The new base"] {
            let err = validate_history_revision(&state, &root, "topic", context)
                .await
                .unwrap_err();
            assert!(err.message.contains("ambiguous") && err.message.contains(context));
            for value in ["main", "refs/heads/topic", "refs/tags/topic", tag.trim()] {
                validate_history_revision(&state, &root, value, context)
                    .await
                    .unwrap();
            }
        }
        for invalid in [
            "source",
            "refs/tags/source",
            "only-tag",
            "main~1",
            "missing",
            topic.trim(),
        ] {
            assert!(
                history_switch_branch(&state, &root, invalid).await.is_err(),
                "{invalid}"
            );
        }
        assert_eq!(
            history_switch_branch(&state, &root, "main").await.unwrap(),
            "main"
        );
        let switch = history_switch_branch(&state, &root, "refs/heads/source")
            .await
            .unwrap();
        assert_eq!(switch, "source");
        assert_eq!(git(&dir, &["show-ref", "--head"]), before);
        let sources = rebase_sources(
            &state,
            &root,
            "refs/tags/topic",
            Some("refs/heads/topic"),
            Some(&switch),
        )
        .await
        .unwrap();
        assert_eq!(sources.upstream, tag.trim());
        assert_eq!(sources.onto.as_deref(), Some(topic.trim()));
        let options = history::RebaseBranchOptions {
            switch_branch: Some(switch),
            onto: sources.onto,
            ..Default::default()
        };
        let result = start_reviewed_rebase(
            &state,
            &target,
            &json!({"root":root}),
            &sources.upstream,
            &options,
        )
        .await
        .unwrap();
        assert!(result.is_success(), "{}", result.output());
        assert_eq!(
            git(&dir, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/source"
        );
        assert_eq!(git(&dir, &["rev-parse", "HEAD^"]), topic);
        assert_eq!(git(&dir, &["rev-parse", "refs/heads/main"]), tag);
        assert_eq!(git(&dir, &["rev-parse", "refs/tags/source"]), tag);
        assert_eq!(git(&dir, &["show", ":mine"]), "replay me\n");
        assert_eq!(
            std::fs::read(dir.join("onto")).unwrap(),
            b"branch not tag\n"
        );
    }

    #[test]
    fn history_dialog_ignores_values_hidden_by_removed_options() {
        let payload = json!({"onto":"base/B", "message":"old message"});
        assert_eq!(dialog_onto(&payload, &[]).unwrap(), None);
        assert_eq!(
            dialog_onto(&payload, &["onto".into()]).unwrap().as_deref(),
            Some("base/B")
        );
        assert!(dialog_onto(&json!({}), &["onto".into()]).is_err());
        assert!(dialog_onto(&payload, &["onto".into(), "interactive".into()]).is_err());
        let opts = merge_options_from_flags(&[], str_field(&payload, "message"), SmartPolicy::Fail);
        assert!(opts.message.is_none());
    }

    #[tokio::test]
    async fn reviewed_merge_prompt_binds_source_and_retains_flags() {
        use test_support::{commit_all, git, isolated, write};
        if !isolated("handlers::ops::tests::reviewed_merge_prompt_binds_source_and_retains_flags") {
            return;
        }
        let mut cleanup = test_support::Cleanup::new();
        let a = cleanup.repo("merge-prompt-a");
        let b = cleanup.repo("merge-prompt-b");
        git(&a, &["branch", "topic"]);
        write(&a, "a.txt", "dirty A");
        let snapshot = |dir: &Path| {
            (
                git(dir, &["rev-parse", "HEAD"]),
                git(dir, &["symbolic-ref", "HEAD"]),
                git(dir, &["ls-files", "--stage"]),
                git(dir, &["stash", "list", "--format=%H"]),
                std::fs::read(dir.join("a.txt")).unwrap(),
            )
        };
        let original = snapshot(&a);
        write(&b, "a.txt", "1\n2\n3\n4\n5\n6\n7\n");
        commit_all(&b, "base");
        git(&b, &["switch", "-c", "topic"]);
        write(&b, "a.txt", "topic\n2\n3\n4\n5\n6\n7\n");
        commit_all(&b, "reviewed");
        let source = git(&b, &["rev-parse", "HEAD"]);
        git(&b, &["switch", "-c", "advanced"]);
        write(&b, "later", "not reviewed");
        commit_all(&b, "advanced");
        git(&b, &["switch", "main"]);
        write(&b, "a.txt", "1\n2\n3\n4\n5\n6\ndirty\n");
        write(&b, "other", "staged");
        git(&b, &["add", "other"]);
        let before = snapshot(&b);
        git(&b, &["config", "merge.autoStash", "true"]);
        let state = test_state();
        state.repos.open(&a).await.unwrap().unwrap();
        state.repos.open(&b).await.unwrap().unwrap();
        state.set_active_root(Some(root_of(&a)));
        let (target, _) = merge_dialog_preview(&state, &root_of(&b), None).unwrap();
        let payload = json!({"root":root_of(&b),"options":["no-ff","commit-msg"],"branch":"refs/heads/topic","message":"reviewed B"});
        let (shown, waiting) = tokio::sync::oneshot::channel();
        let (answer, ready) = tokio::sync::oneshot::channel();
        let submit = run_merge_dialog(&state, &target, &payload, |props| async move {
            shown.send(props).unwrap();
            Ok(Some(ready.await.unwrap()))
        });
        let move_source = async {
            let props = waiting.await.unwrap();
            git(&b, &["branch", "-f", "topic", "advanced"]);
            answer.send(json!({"button":"smart"})).unwrap();
            props
        };
        let (result, props) = tokio::join!(submit, move_source);
        assert_eq!(snapshot(&b), before);
        assert!(!b.join("later").exists());
        assert!(result.unwrap_err().message.contains("Reopen"));
        assert_eq!(props["root"], root_of(&b));
        assert_eq!(
            props["revision"],
            format!("refs/heads/topic ({})", source.trim())
        );
        assert_eq!(snapshot(&a), original);
        git(&b, &["branch", "-f", "topic", source.trim()]);
        assert!(
            run_merge_dialog(&state, &target, &payload, |_| async { Ok(None) })
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(snapshot(&b), before);
        let (_, outcome) = run_merge_dialog(&state, &target, &payload, |_| async {
            Ok(Some(json!({"button":"smart"})))
        })
        .await
        .unwrap()
        .unwrap();
        assert!(outcome.is_success(), "{outcome:?}");
        assert_eq!(git(&b, &["rev-parse", "HEAD^1"]), before.0);
        assert_eq!(git(&b, &["rev-parse", "HEAD^2"]), source);
        assert_eq!(git(&b, &["log", "-1", "--format=%s"]).trim(), "reviewed B");
        assert_eq!(git(&b, &["show", ":other"]), "staged");
        assert_eq!(
            std::fs::read(b.join("a.txt")).unwrap(),
            b"topic\n2\n3\n4\n5\n6\ndirty\n"
        );
        assert_eq!(snapshot(&a), original);
    }

    #[tokio::test]
    async fn reviewed_rebase_replay_protects_paths_hidden_only_by_new_upstream() {
        use test_support::{commit_all, git, isolated, write};
        if !isolated("handlers::ops::tests::reviewed_rebase_replay_protects_paths_hidden_only_by_new_upstream") {
            return;
        }
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("replay-ignore");
        git(&dir, &["switch", "-c", "incoming"]);
        write(&dir, ".gitignore", "private\n");
        commit_all(&dir, "ignore");
        let tip = git(&dir, &["rev-parse", "HEAD"]);
        git(&dir, &["switch", "main"]);
        write(&dir, "private", "historical");
        commit_all(&dir, "create");
        git(&dir, &["mv", "private", "archived"]);
        commit_all(&dir, "archive");
        write(&dir, "a.txt", "older stash");
        git(&dir, &["stash", "push", "-m", "retain me"]);
        let prior = git(&dir, &["rev-parse", "refs/stash"]);
        write(&dir, "private", "untracked local bytes");
        let state = test_state();
        state.repos.open(&dir).await.unwrap().unwrap();
        let root = root_of(&dir);
        let (target, _) = rebase_dialog_preview(&state, &root).unwrap();
        let payload = json!({"root":root,"upstream":"refs/heads/incoming"});
        let opts = history::RebaseBranchOptions::default();
        let snapshot = || {
            (
                git(&dir, &["show-ref", "--head"]),
                git(&dir, &["ls-files", "--stage"]),
                git(&dir, &["stash", "list", "--format=%H"]),
                std::fs::read(dir.join("private")).ok(),
                std::fs::read(dir.join("archived")).unwrap(),
            )
        };
        let before = snapshot();
        let denial = start_reviewed_rebase(&state, &target, &payload, tip.trim(), &opts).await;
        assert_eq!(snapshot(), before);
        assert!(denial.unwrap_err().message.contains("untracked"));
        let direct = history::rebase_branch(
            &state.executor,
            &dir,
            tip.trim(),
            &opts,
            &mut StashSaver::new(true),
        )
        .await
        .unwrap();
        assert!(
            matches!(direct, OperationOutcome::LocalChanges{untracked:true,files,..} if files==["private"])
        );
        assert_eq!(snapshot(), before);
        // Explicit Smart can save previously visible untracked bytes, then
        // restore them even when the newly checked-out rules hide the path.
        write(&dir, "a.txt", "tracked edit");
        let outcome = apply_rebase_smart_policy(
            &state.executor,
            &dir,
            tip.trim(),
            &opts,
            Some(SmartPolicy::Smart),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(outcome.is_success(), "{outcome:?}");
        assert_eq!(git(&dir, &["rev-parse", "HEAD~2"]), tip);
        assert_eq!(git(&dir, &["rev-parse", "stash@{1}"]), prior);
        assert_eq!(
            git(&dir, &["show", "stash@{0}^3:private"]),
            "untracked local bytes"
        );
        assert_eq!(
            std::fs::read(dir.join("private")).unwrap(),
            b"untracked local bytes"
        );
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"tracked edit");
        assert_eq!(std::fs::read(dir.join("archived")).unwrap(), before.4);
    }

    #[tokio::test]
    async fn reviewed_merge_and_rebase_preserve_untracked_files_when_stashing_changes_to_ignore_rules(
    ) {
        use test_support::{commit_all, git, isolated, write};
        if !isolated("handlers::ops::tests::reviewed_merge_and_rebase_preserve_untracked_files_when_stashing_changes_to_ignore_rules") {
            return;
        }
        let mut cleanup = test_support::Cleanup::new();
        for action in ["direct-rebase", "smart-rebase", "smart-merge"] {
            let repo = cleanup.repo("ignore-rules-history");
            write(&repo, "sub/.gitignore", "private\n");
            commit_all(&repo, "ignore private");
            git(&repo, &["switch", "-c", "topic"]);
            write(&repo, "sub/private", "incoming");
            git(&repo, &["add", "-f", "sub/private"]);
            commit_all(&repo, "upstream");
            let oid = git(&repo, &["rev-parse", "HEAD"]);
            git(&repo, &["switch", "main"]);
            write(&repo, "sub/.gitignore", "!private\n");
            write(&repo, "sub/private", "irreplaceable");
            assert_eq!(
                git(&repo, &["ls-files", "--others", "--exclude-standard"]),
                "sub/private\n"
            );
            let state = test_state();
            let snapshot = || {
                (
                    git(&repo, &["show-ref", "--head"]),
                    git(&repo, &["ls-files", "--stage"]),
                    git(&repo, &["stash", "list", "--format=%H"]),
                    std::fs::read(repo.join("sub/private")).unwrap(),
                    std::fs::read(repo.join("sub/.gitignore")).unwrap(),
                )
            };
            let before = snapshot();
            let opts = history::RebaseBranchOptions::default();
            let result = match action {
                "direct-rebase" => history::rebase_branch(
                    &state.executor,
                    &repo,
                    oid.trim(),
                    &opts,
                    &mut StashSaver::new(true),
                )
                .await
                .map_err(RpcError::from),
                "smart-rebase" => apply_rebase_smart_policy(
                    &state.executor,
                    &repo,
                    oid.trim(),
                    &opts,
                    Some(SmartPolicy::Smart),
                )
                .await
                .map(Option::unwrap),
                _ => apply_merge_smart_policy(
                    &state.executor,
                    &repo,
                    oid.trim(),
                    &[],
                    None,
                    Some(SmartPolicy::Smart),
                )
                .await
                .map(Option::unwrap),
            };
            assert_eq!(snapshot(), before, "{action}");
            assert!(
                result.unwrap_err().message.contains(".gitignore"),
                "{action}"
            );
        }
    }

    #[tokio::test]
    async fn reviewed_merge_and_rebase_preserve_ignored_files() {
        use test_support::{commit_all, git, isolated, write};
        if !isolated("handlers::ops::tests::reviewed_merge_and_rebase_preserve_ignored_files") {
            return;
        }
        let mut cleanup = test_support::Cleanup::new();
        for action in [
            "rebase",
            "merge",
            "no-ff",
            "ff-only",
            "smart-rebase",
            "smart-merge",
        ] {
            let repo = cleanup.repo("ignored-history");
            write(&repo, ".gitignore", "cache/\n");
            commit_all(&repo, "ignore cache");
            git(&repo, &["switch", "-c", "topic"]);
            write(&repo, "cache/file", "incoming");
            git(&repo, &["add", "-f", "cache/file"]);
            commit_all(&repo, "upstream");
            let oid = git(&repo, &["rev-parse", "HEAD"]);
            git(&repo, &["switch", "main"]);
            if action == "no-ff" {
                write(&repo, "diverge", "main");
                commit_all(&repo, "diverge");
            }
            write(&repo, "cache/file", "irreplaceable");
            if action.starts_with("smart") {
                write(&repo, "a.txt", "dirty");
            }
            let state = test_state();
            state.repos.open(&repo).await.unwrap().unwrap();
            let root = root_of(&repo);
            let (target, _) = merge_dialog_preview(&state, &root, None).unwrap();
            let payload = json!({"root":root,"branch":"refs/heads/topic","options":[action]});
            let snapshot = || {
                (
                    git(&repo, &["show-ref", "--head"]),
                    git(&repo, &["ls-files", "--stage"]),
                    git(&repo, &["stash", "list", "--format=%H"]),
                    std::fs::read(repo.join("cache/file")).unwrap(),
                    std::fs::read(repo.join("a.txt")).unwrap(),
                )
            };
            let before = snapshot();
            let opts = history::RebaseBranchOptions::default();
            let result = match action {
                "rebase" => {
                    start_reviewed_rebase(&state, &target, &payload, oid.trim(), &opts).await
                }
                "smart-rebase" => apply_rebase_smart_policy(
                    &state.executor,
                    &repo,
                    oid.trim(),
                    &opts,
                    Some(SmartPolicy::Smart),
                )
                .await
                .map(Option::unwrap),
                "smart-merge" => apply_merge_smart_policy(
                    &state.executor,
                    &repo,
                    oid.trim(),
                    &[],
                    None,
                    Some(SmartPolicy::Smart),
                )
                .await
                .map(Option::unwrap),
                _ => run_merge_dialog(&state, &target, &payload, |_| async {
                    panic!("An ignored collision is not stashable")
                })
                .await
                .map(|r| r.unwrap().1),
            };
            assert_eq!(snapshot(), before, "{action}");
            assert!(result.unwrap_err().message.contains("ignored"), "{action}");
            if action == "merge" {
                std::fs::rename(repo.join("cache/file"), repo.join("cache/other")).unwrap();
                let (_, outcome) = run_merge_dialog(&state, &target, &payload, |_| async {
                    panic!("unrelated ignored path must not prompt")
                })
                .await
                .unwrap()
                .unwrap();
                assert!(outcome.is_success(), "{outcome:?}");
                assert_eq!(git(&repo, &["rev-parse", "HEAD"]), oid);
                assert_eq!(
                    std::fs::read(repo.join("cache/other")).unwrap(),
                    b"irreplaceable"
                );
                assert_eq!(std::fs::read(repo.join("cache/file")).unwrap(), b"incoming");
            }
        }
    }

    #[tokio::test]
    async fn dialog_flags_merge_controls_the_result_in_the_reviewed_checkout() {
        use test_support::{commit_all, git, isolated, write};
        if !isolated(
            "handlers::ops::tests::dialog_flags_merge_controls_the_result_in_the_reviewed_checkout",
        ) {
            return;
        }
        let mut cleanup = test_support::Cleanup::new();
        let a = cleanup.repo("merge-options-a");
        git(&a, &["branch", "topic"]);
        write(&a, "a.txt", "dirty A");
        let untouched = || {
            (
                git(&a, &["show-ref", "--head"]),
                git(&a, &["ls-files", "--stage"]),
                std::fs::read(a.join("a.txt")).unwrap(),
            )
        };
        let original = untouched();
        for flags in [
            &["no-ff", "commit-msg", "no-verify"][..],
            &["squash", "no-commit"],
            &["no-ff", "no-commit"],
            &["ff-only"],
        ] {
            let b = cleanup.repo("merge-options-b");
            let before = git(&b, &["rev-parse", "HEAD"]);
            git(&b, &["switch", "-c", "topic"]);
            write(&b, "b.txt", "reviewed");
            commit_all(&b, "B");
            let topic = git(&b, &["rev-parse", "HEAD"]);
            git(&b, &["switch", "main"]);
            let state = test_state();
            state.repos.open(&a).await.unwrap().unwrap();
            state.repos.open(&b).await.unwrap().unwrap();
            state.set_active_root(Some(root_of(&a)));
            let (target, _) = merge_dialog_preview(&state, &root_of(&b), None).unwrap();
            let payload = json!({"root":root_of(&b),"options":flags,"branch":"refs/heads/topic","message":"B merge"});
            let root = target.resolve_root(&state, &payload).await.unwrap();
            let outcome = apply_merge_smart_policy(
                &state.executor,
                Path::new(&root),
                payload["branch"].as_str().unwrap(),
                &str_list_field(&payload, "options"),
                str_field(&payload, "message"),
                Some(SmartPolicy::Fail),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(outcome.is_success(), "{}", outcome.output());
            let head = git(&b, &["rev-parse", "HEAD"]);
            if flags.contains(&"no-commit") {
                assert_eq!(head, before);
                assert_eq!(
                    b.join(".git/MERGE_HEAD").is_file(),
                    !flags.contains(&"squash")
                );
            } else if flags.contains(&"ff-only") {
                assert_eq!(head, topic);
            } else {
                assert_eq!(git(&b, &["rev-parse", "HEAD^1"]), before);
                assert_eq!(git(&b, &["rev-parse", "HEAD^2"]), topic);
                assert_eq!(git(&b, &["log", "-1", "--format=%s"]).trim(), "B merge");
            }
            assert!(state
                .executor
                .console_history()
                .iter()
                .any(|line| line.text.contains(" merge ")
                    && line.text.contains("--no-verify") == flags.contains(&"no-verify")));
            assert_eq!(git(&b, &["show", ":b.txt"]), "reviewed");
            assert_eq!(std::fs::read(b.join("b.txt")).unwrap(), b"reviewed");
            assert_eq!(untouched(), original);
        }
    }

    #[tokio::test]
    async fn dialog_flags_rebase_controls_topology_and_retains_empty_commits() {
        use test_support::{commit_all, git, isolated, write};
        if !isolated(
            "handlers::ops::tests::dialog_flags_rebase_controls_topology_and_retains_empty_commits",
        ) {
            return;
        }
        let mut cleanup = test_support::Cleanup::new();
        let a = cleanup.repo("topology-a");
        write(&a, "a.txt", "A staged");
        git(&a, &["add", "a.txt"]);
        write(&a, "a.txt", "A unstaged");
        let untouched = || {
            (
                git(&a, &["show-ref", "--head"]),
                git(&a, &["ls-files", "--stage"]),
                std::fs::read(a.join("a.txt")).unwrap(),
            )
        };
        let original = untouched();
        for flags in [
            &["rebase-merges", "keep-empty"][..],
            &[],
            &["root", "keep-empty"],
        ] {
            let b = cleanup.repo("topology-b");
            git(&b, &["switch", "-c", "side"]);
            write(&b, "side", "side");
            commit_all(&b, "side");
            let sibling = git(&b, &["rev-parse", "side"]);
            git(&b, &["switch", "-c", "topic", "main"]);
            write(&b, "topic", "topic");
            commit_all(&b, "topic");
            git(&b, &["commit", "--allow-empty", "-qm", "intentional empty"]);
            git(&b, &["merge", "--no-ff", "-m", "combine", "side"]);
            git(&b, &["switch", "main"]);
            write(&b, "upstream", "upstream");
            commit_all(&b, "upstream");
            let main = git(&b, &["rev-parse", "main"]);
            git(&b, &["switch", "topic"]);
            let preserve = flags.contains(&"rebase-merges");
            git(
                &b,
                &[
                    "config",
                    "rebase.rebaseMerges",
                    if preserve { "false" } else { "true" },
                ],
            );
            let state = test_state();
            state.repos.open(&a).await.unwrap().unwrap();
            state.repos.open(&b).await.unwrap().unwrap();
            state.set_active_root(Some(root_of(&a)));
            let root = root_of(&b);
            let (target, _) = rebase_dialog_preview(&state, &root).unwrap();
            let all = flags.contains(&"root");
            let payload = json!({"root":root,"upstream":if all {""} else {"refs/heads/main"},"options":flags});
            let upstream = str_field(&payload, "upstream").unwrap_or_else(|| "HEAD".to_owned());
            let sources = rebase_sources(&state, &root, &upstream, None, None)
                .await
                .unwrap();
            let options = rebase_dialog_options(&str_list_field(&payload, "options"), None, None);
            let outcome =
                start_reviewed_rebase(&state, &target, &payload, &sources.upstream, &options)
                    .await
                    .unwrap();
            assert!(outcome.is_success(), "{}", outcome.output());
            assert_eq!(
                git(&b, &["rev-list", "--count", "--merges", "HEAD"]).trim(),
                if preserve { "1" } else { "0" }
            );
            assert!(git(&b, &["log", "--format=%s"])
                .lines()
                .any(|s| s == "intentional empty"));
            assert_eq!(git(&b, &["rev-parse", "side"]), sibling);
            assert_eq!(git(&b, &["rev-parse", "main"]), main);
            assert_eq!(
                git(&b, &["symbolic-ref", "HEAD"]).trim(),
                "refs/heads/topic"
            );
            assert_eq!(b.join("upstream").exists(), !all);
            assert_eq!(git(&b, &["show", ":topic"]), "topic");
            assert_eq!(std::fs::read(b.join("side")).unwrap(), b"side");
            assert!(git(&b, &["status", "--porcelain"]).is_empty());
            assert!(state.executor.console_history().iter().any(|line| line
                .text
                .contains(" rebase ")
                && line.text.contains("--root") == all
                && line.text.contains("--keep-empty") == flags.contains(&"keep-empty")));
            assert_eq!(untouched(), original);
        }
    }

    #[tokio::test]
    async fn reset_editable_target_pins_checkout_and_applies_only_confirmed_mode() {
        use test_support::{commit_all, git, isolated, write};
        if !isolated("handlers::ops::tests::reset_editable_target_pins_checkout_and_applies_only_confirmed_mode") {
            return;
        }
        let mut cleanup = test_support::Cleanup::new();
        let a = cleanup.repo("reset-neighbor");
        write(&a, "a.txt", "A staged");
        git(&a, &["add", "a.txt"]);
        write(&a, "a.txt", "A unstaged");
        let snapshot = |dir: &Path| {
            (
                git(dir, &["show-ref", "--head"]),
                git(dir, &["ls-files", "--stage"]),
                std::fs::read(dir.join("a.txt")).unwrap(),
            )
        };
        let original = snapshot(&a);
        for mode in ["soft", "mixed", "hard", "keep"] {
            let b = cleanup.repo("reset-reviewed");
            let base = git(&b, &["rev-parse", "HEAD"]);
            git(&b, &["branch", "topic"]);
            write(&b, "tip", "B committed");
            commit_all(&b, "B tip");
            git(&b, &["tag", "topic"]);
            git(&b, &["branch", "same-tip"]);
            if mode != "keep" {
                write(&b, "a.txt", "B staged");
                git(&b, &["add", "a.txt"]);
            }
            write(&b, "a.txt", "B unstaged");
            let state = test_state();
            state.repos.open(&a).await.unwrap().unwrap();
            let repo = state.repos.open(&b).await.unwrap().unwrap();
            state.set_active_root(Some(root_of(&a)));
            let root = root_of(&b);
            let target = ResetTarget::Editable(
                HistoryDialog::new(&repo, &repo.info()),
                RebaseWorktreePin::capture(repo.root(), repo.git_dir()).unwrap(),
            );
            let before = snapshot(&b);
            if mode == "mixed" {
                for bad in [
                    json!({"mode":"mixed","target":"a.txt"}),
                    json!({"mode":"hard","target":"topic"}),
                    json!({"mode":"unknown","target":"HEAD~1"}),
                    json!({"mode":"hard","target":"HEAD~1","root":root_of(&a)}),
                ] {
                    assert!(target.apply(&state, &root, &bad).await.is_err());
                    assert_eq!(snapshot(&b), before);
                }
                git(&b, &["symbolic-ref", "HEAD", "refs/heads/same-tip"]);
                assert!(target
                    .apply(&state, &root, &json!({"mode":"hard","target":"HEAD~1"}))
                    .await
                    .is_err());
                assert_eq!(snapshot(&b), before);
                git(&b, &["symbolic-ref", "HEAD", "refs/heads/main"]);
            }
            let selected = if mode == "keep" {
                "refs/heads/topic"
            } else {
                base.trim()
            };
            let applied = target
                .apply(&state, &root, &json!({"mode":mode,"target":selected}))
                .await
                .unwrap();
            assert!(applied.is_success(), "{mode}: {}", applied.output());
            assert_eq!(git(&b, &["rev-parse", "HEAD"]), base);
            assert_eq!(git(&b, &["symbolic-ref", "HEAD"]).trim(), "refs/heads/main");
            assert_eq!(
                git(&b, &["rev-parse", "same-tip"]),
                git(&b, &["rev-parse", "refs/tags/topic"])
            );
            assert_eq!(
                git(&b, &["show", ":a.txt"]),
                if mode == "soft" {
                    "B staged"
                } else {
                    "hello\n"
                }
            );
            assert_eq!(git(&b, &["ls-files", "tip"]).is_empty(), mode != "soft");
            assert_eq!(
                std::fs::read_to_string(b.join("a.txt")).unwrap(),
                if mode == "hard" {
                    "hello\n"
                } else {
                    "B unstaged"
                }
            );
            assert_eq!(b.join("tip").exists(), matches!(mode, "soft" | "mixed"));
            assert_eq!(snapshot(&a), original);
        }
    }

    #[tokio::test]
    async fn history_dialog_targets_only_the_open_clone_and_merges_the_message_and_parents() {
        use test_support::{commit_all, git, write};
        let mut cleanup = test_support::Cleanup::new();
        let seed = cleanup.repo("history-dialog");
        let base = cleanup.dir("history-pair").canonicalize().unwrap();
        let a = base.join("a/project");
        let b = base.join("b/project");
        git(&seed, &["clone", ".", a.to_str().unwrap()]);
        git(&seed, &["clone", ".", b.to_str().unwrap()]);
        git(&a, &["branch", "feature/B"]);
        write(&a, "a.txt", "dirty A");
        git(&b, &["config", "user.name", "Fixture"]);
        git(&b, &["config", "user.email", "fixture@example.com"]);
        git(&b, &["checkout", "-qb", "feature/B"]);
        write(&b, "feature.txt", "only B\n");
        commit_all(&b, "feature B");
        let feature = git(&b, &["rev-parse", "HEAD"]);
        git(&b, &["checkout", "-q", "main"]);
        write(&b, "local.txt", "local\n");
        commit_all(&b, "local B");
        let before = git(&b, &["rev-parse", "HEAD"]);
        git(&b, &["branch", "other"]);
        git(&b, &["tag", "feature/B"]);
        let state = test_state();
        state.repos.open(&a).await.unwrap().unwrap();
        state.repos.open(&b).await.unwrap().unwrap();
        state.set_active_root(Some(root_of(&a)));
        let (target, _) = merge_dialog_preview(&state, &root_of(&b), None).unwrap();
        let peer = || {
            (
                git(&a, &["show-ref", "--head"]),
                git(&a, &["ls-files", "--stage"]),
                std::fs::read(a.join("a.txt")).unwrap(),
            )
        };
        let original = peer();
        let payload = json!({"root":root_of(&b),"branch":"refs/heads/feature/B","message":"Combine B\n\nOnly the selected feature","options":["commit-msg"]});
        assert!(target
            .resolve_root(&state, &json!({"root":root_of(&a)}))
            .await
            .is_err());
        git(&b, &["checkout", "-q", "other"]);
        assert!(target.resolve_root(&state, &payload).await.is_err());
        git(&b, &["checkout", "-q", "main"]);
        let root = target.resolve_root(&state, &payload).await.unwrap();
        let outcome = apply_merge_smart_policy(
            &state.executor,
            Path::new(&root),
            payload["branch"].as_str().unwrap(),
            &str_list_field(&payload, "options"),
            str_field(&payload, "message"),
            Some(SmartPolicy::Fail),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(outcome.is_success(), "{}", outcome.output());
        assert_eq!(
            git(&b, &["log", "-1", "--format=%B"]).trim_end(),
            payload["message"].as_str().unwrap()
        );
        assert_eq!(git(&b, &["rev-parse", "HEAD^1"]), before);
        assert_eq!(git(&b, &["rev-parse", "HEAD^2"]), feature);
        assert_eq!(git(&b, &["rev-parse", "other"]), before);
        assert_eq!(git(&b, &["show", ":feature.txt"]), "only B\n");
        assert_eq!(std::fs::read(b.join("local.txt")).unwrap(), b"local\n");
        assert_eq!(peer(), original);
        assert!(target.resolve_root(&state, &payload).await.is_err());
    }

    #[test]
    fn merge_options_from_flags_maps_all_dialog_flags() {
        let flags: Vec<String> = [
            "no-commit",
            "squash",
            "no-ff",
            "ff-only",
            "no-verify",
            "allow-unrelated-histories",
            "commit-msg",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let opts = merge_options_from_flags(&flags, Some("msg".into()), SmartPolicy::Fail);
        assert_eq!(opts.message.as_deref(), Some("msg"));
        assert!(opts.no_commit);
        assert!(opts.squash);
        assert!(opts.no_ff);
        assert!(opts.ff_only);
        assert!(opts.no_verify);
        assert!(opts.allow_unrelated_histories);
    }

    #[test]
    fn pull_options_from_flags_maps_all_dialog_flags_and_enforces_rebase_exclusion() {
        let merge_flags: Vec<String> = ["ff-only", "no-ff", "squash", "no-commit", "no-verify"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let merge_opts = pull_options_from_flags(&merge_flags);
        assert!(!merge_opts.rebase);
        assert!(merge_opts.ff_only);
        assert!(merge_opts.no_ff);
        assert!(merge_opts.squash);
        assert!(merge_opts.no_commit);
        assert!(merge_opts.no_verify);
        assert!(merge_opts.autostash);

        let rebase_flags: Vec<String> = [
            "rebase",
            "ff-only",
            "no-ff",
            "squash",
            "no-commit",
            "no-verify",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let rebase_opts = pull_options_from_flags(&rebase_flags);
        assert!(rebase_opts.rebase);
        assert!(!rebase_opts.ff_only);
        assert!(!rebase_opts.no_ff);
        assert!(!rebase_opts.squash);
        assert!(!rebase_opts.no_commit);
        assert!(rebase_opts.no_verify);
        assert!(rebase_opts.autostash);
    }

    #[tokio::test]
    async fn merge_and_rebase_smart_policy_preserve_unrelated_changes_across_force_cancel_and_smart(
    ) {
        let mut cleanup = test_support::Cleanup::new();
        let dir = cleanup.repo("ops-smart-policy");
        test_support::write(&dir, "a.txt", "line1\nline2\nline3\nline4\nline5\n");
        test_support::write(&dir, "b.txt", "base-b\n");
        test_support::write(&dir, "c.txt", "base-c\n");
        test_support::commit_all(&dir, "base");

        test_support::git(&dir, &["checkout", "-qb", "side"]);
        test_support::write(&dir, "a.txt", "line1-side\nline2\nline3\nline4\nline5\n");
        test_support::commit_all(&dir, "side-a");
        test_support::git(&dir, &["checkout", "-q", "main"]);
        test_support::write(&dir, "m.txt", "main-m\n");
        test_support::commit_all(&dir, "main-m");

        test_support::write(&dir, "a.txt", "line1\nline2\nline3\nline4\nline5-dirty\n");
        test_support::write(&dir, "b.txt", "staged-b\n");
        test_support::git(&dir, &["add", "b.txt"]);
        test_support::write(&dir, "c.txt", "unstaged-c\n");
        test_support::write(&dir, "u.txt", "untracked-u\n");

        let status_before = String::from_utf8_lossy(
            &std::process::Command::new("git")
                .args(["status", "--porcelain=v2"])
                .current_dir(&dir)
                .output()
                .unwrap()
                .stdout,
        )
        .into_owned();
        let state = test_state();

        // Force & cancel both reject/abort without touching tracked, staged, or untracked edits.
        let force_merge = apply_merge_smart_policy(
            &state.executor,
            &dir,
            "side",
            &[],
            None,
            Some(SmartPolicy::Force),
        )
        .await
        .unwrap_err();
        assert!(force_merge.message.contains("Force merge is unavailable"));
        assert!(
            apply_merge_smart_policy(&state.executor, &dir, "side", &[], None, None)
                .await
                .unwrap()
                .is_none()
        );

        let rebase_opts = history::RebaseBranchOptions {
            switch_branch: Some("side".into()),
            ..Default::default()
        };
        let force_rebase = apply_rebase_smart_policy(
            &state.executor,
            &dir,
            "main",
            &rebase_opts,
            Some(SmartPolicy::Force),
        )
        .await
        .unwrap_err();
        assert_eq!(force_rebase.code, "invalid");
        assert!(force_rebase.message.contains("Force rebase is unavailable"));
        assert!(
            apply_rebase_smart_policy(&state.executor, &dir, "main", &rebase_opts, None)
                .await
                .unwrap()
                .is_none()
        );

        for (file, expected) in [
            ("a.txt", "line1\nline2\nline3\nline4\nline5-dirty\n"),
            ("b.txt", "staged-b\n"),
            ("c.txt", "unstaged-c\n"),
            ("u.txt", "untracked-u\n"),
        ] {
            assert_eq!(std::fs::read_to_string(dir.join(file)).unwrap(), expected);
        }
        let status_after_refusal = String::from_utf8_lossy(
            &std::process::Command::new("git")
                .args(["status", "--porcelain=v2"])
                .current_dir(&dir)
                .output()
                .unwrap()
                .stdout,
        )
        .into_owned();
        assert_eq!(status_after_refusal, status_before);

        // Smart Rebase stashes, switches/rebases, and restores tracked, staged, and untracked changes.
        let rebased = apply_rebase_smart_policy(
            &state.executor,
            &dir,
            "main",
            &rebase_opts,
            Some(SmartPolicy::Smart),
        )
        .await
        .unwrap()
        .expect("smart rebase outcome");
        assert!(rebased.is_success(), "{rebased:?}");
        assert_eq!(
            std::fs::read_to_string(dir.join("m.txt")).unwrap(),
            "main-m\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "line1-side\nline2\nline3\nline4\nline5-dirty\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("b.txt")).unwrap(),
            "staged-b\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("c.txt")).unwrap(),
            "unstaged-c\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("u.txt")).unwrap(),
            "untracked-u\n"
        );
        let porcelain = String::from_utf8_lossy(
            &std::process::Command::new("git")
                .args(["status", "--porcelain"])
                .current_dir(&dir)
                .output()
                .unwrap()
                .stdout,
        )
        .into_owned();
        assert!(porcelain.contains(" M a.txt\n"), "{porcelain}");
        assert!(porcelain.contains("M  b.txt\n"), "{porcelain}");
        assert!(porcelain.contains(" M c.txt\n"), "{porcelain}");
        assert!(porcelain.contains("?? u.txt\n"), "{porcelain}");

        // Smart Merge stashes, merges, and restores staged, unstaged, and untracked changes.
        let merge_dir = cleanup.repo("ops-smart-merge");
        test_support::write(&merge_dir, "a.txt", "line1\nline2\nline3\nline4\nline5\n");
        test_support::write(&merge_dir, "b.txt", "base-b\n");
        test_support::write(&merge_dir, "c.txt", "base-c\n");
        test_support::commit_all(&merge_dir, "base");
        test_support::git(&merge_dir, &["checkout", "-qb", "side"]);
        test_support::write(
            &merge_dir,
            "a.txt",
            "line1-side\nline2\nline3\nline4\nline5\n",
        );
        test_support::commit_all(&merge_dir, "side-a");
        test_support::git(&merge_dir, &["checkout", "-q", "main"]);
        test_support::write(
            &merge_dir,
            "a.txt",
            "line1\nline2\nline3\nline4\nline5-dirty\n",
        );
        test_support::write(&merge_dir, "b.txt", "staged-b\n");
        test_support::git(&merge_dir, &["add", "b.txt"]);
        test_support::write(&merge_dir, "c.txt", "unstaged-c\n");
        test_support::write(&merge_dir, "u.txt", "untracked-u\n");
        let merged = apply_merge_smart_policy(
            &state.executor,
            &merge_dir,
            "side",
            &[],
            None,
            Some(SmartPolicy::Smart),
        )
        .await
        .unwrap()
        .expect("smart merge outcome");
        assert!(merged.is_success(), "{merged:?}");
        assert_eq!(
            std::fs::read_to_string(merge_dir.join("a.txt")).unwrap(),
            "line1-side\nline2\nline3\nline4\nline5-dirty\n"
        );
        assert_eq!(
            std::fs::read_to_string(merge_dir.join("b.txt")).unwrap(),
            "staged-b\n"
        );
        assert_eq!(
            std::fs::read_to_string(merge_dir.join("c.txt")).unwrap(),
            "unstaged-c\n"
        );
        assert_eq!(
            std::fs::read_to_string(merge_dir.join("u.txt")).unwrap(),
            "untracked-u\n"
        );
        let merge_porcelain = String::from_utf8_lossy(
            &std::process::Command::new("git")
                .args(["status", "--porcelain"])
                .current_dir(&merge_dir)
                .output()
                .unwrap()
                .stdout,
        )
        .into_owned();
        assert!(merge_porcelain.contains(" M a.txt\n"), "{merge_porcelain}");
        assert!(merge_porcelain.contains("M  b.txt\n"), "{merge_porcelain}");
        assert!(merge_porcelain.contains(" M c.txt\n"), "{merge_porcelain}");
        assert!(merge_porcelain.contains("?? u.txt\n"), "{merge_porcelain}");
    }

    #[tokio::test]
    async fn push_preview_binds_files_to_the_outgoing_range_and_cancel_does_not_mutate_either_root()
    {
        use test_support::{commit_all, git, write};
        let mut cleanup = test_support::Cleanup::new();
        let seed = cleanup.repo("push-range");
        let base = cleanup.dir("push-roots").canonicalize().unwrap();
        let team = base.join("team.git");
        let origin = base.join("origin.git");
        let a = base.join("a/project");
        let b = base.join("b/project");
        let oid = |dir: &Path, rev: &str| git(dir, &["rev-parse", rev]).trim().to_owned();
        let initial = oid(&seed, "HEAD");
        git(&seed, &["branch", "release"]);
        write(&seed, "b.txt", "base-b\n");
        write(&seed, "safe.txt", "unchanged\n");
        commit_all(&seed, "team");
        git(&seed, &["clone", "--bare", ".", team.to_str().unwrap()]);
        write(&seed, "a.txt", "base-a\n");
        commit_all(&seed, "origin");
        git(&seed, &["clone", "--bare", ".", origin.to_str().unwrap()]);
        let state = test_state();
        for (dir, content) in [(&a, "neighbor"), (&b, "chosen")] {
            git(&base, &["clone", "origin.git", dir.to_str().unwrap()]);
            git(dir, &["config", "user.name", "Fixture"]);
            git(dir, &["config", "user.email", "fixture@example.com"]);
            git(dir, &["remote", "add", "team", team.to_str().unwrap()]);
            for name in ["main", "release"] {
                git(
                    dir,
                    &[
                        "update-ref",
                        &format!("refs/remotes/team/{name}"),
                        &oid(&team, name),
                    ],
                );
            }
            write(dir, "a.txt", "first-a\n");
            write(dir, "b.txt", content);
            commit_all(dir, "two files");
            write(dir, "a.txt", "latest-a\n");
            commit_all(dir, "one file");
            write(dir, "b.txt", "staged");
            git(dir, &["add", "b.txt"]);
            write(dir, "b.txt", "working");
            state.repos.open(dir).await.unwrap().unwrap();
        }
        let snapshot = || {
            (
                [&origin, &team].map(|repo| git(repo, &["show-ref", "--head"])),
                [&a, &b].map(|repo| {
                    (
                        git(repo, &["show-ref", "--head"]),
                        std::fs::read(repo.join(".git/index")).unwrap(),
                        std::fs::read(repo.join(".git/config")).unwrap(),
                        std::fs::read(repo.join("b.txt")).unwrap(),
                    )
                }),
            )
        };
        let before = snapshot();
        state.set_active_root(Some(root_of(&a)));
        let root = root_of(&b);
        let props =
            push_dialog_props_for_branches(&state, &[(root_of(&a), None), (root.clone(), None)])
                .await
                .unwrap();
        let latest = oid(&b, "main");
        let first = oid(&b, "main^");
        let parent = oid(&origin, "main");
        let row = &props["repos"][1];
        assert_eq!(row["root"], root);
        assert_eq!(row["commits"][1]["hash"], first);
        let mut preview = PushPreview::new(row);
        let select = |target: u32, selection: u32, hashes: &[String]| {
            json!({
                "root": root, "hashes": hashes, "pushPreview": PushPreviewGeneration { target, selection }
            })
        };
        assert!(preview
            .changes(&state, &json!({ "hashes": [first] }))
            .await
            .is_err());
        assert!(preview
            .changes(&state, &select(0, 1, &[oid(&a, "main")]))
            .await
            .is_err());
        assert!(preview
            .changes(&state, &select(0, 2, std::slice::from_ref(&parent)))
            .await
            .is_err());
        let first_selection = select(0, 3, std::slice::from_ref(&first));
        let files = preview.changes(&state, &first_selection).await.unwrap();
        assert_eq!(files[1]["path"], "b.txt");
        let selected = json!({ "change": files[1], "hash": first, "pushPreview": first_selection["pushPreview"] });
        let req = preview.diff(&selected).unwrap();
        assert_eq!(req.repo_root, root);
        assert_eq!(req.before.as_ref(), Some(&parent));
        assert_eq!(req.after.as_ref(), Some(&first));
        assert_eq!(req.path, "b.txt");
        let diff = rebased_core::log::file_diff(
            &state.executor,
            &b,
            &req.path,
            None,
            None,
            req.before.as_deref().unwrap(),
            req.after.as_deref().unwrap(),
            3,
        )
        .await
        .unwrap();
        assert_eq!(
            diff.hunks[0]
                .lines
                .iter()
                .map(|l| l.s.as_str())
                .collect::<Vec<_>>(),
            ["base-b", "chosen"]
        );
        assert!(preview
            .diff(&json!({"hash": first, "change": files[1]}))
            .is_err());
        for mut bogus in [
            json!({ "hash": first, "change": { "root": root, "path": "safe.txt" } }),
            json!({ "hash": first, "change": { "root": root_of(&a), "path": "b.txt" } }),
            json!({ "hash": latest, "change": files[1] }),
        ] {
            bogus["pushPreview"] = first_selection["pushPreview"].clone();
            assert!(preview.diff(&bogus).is_err());
        }
        // Both selections have the same root, right SHA and path, but different bases.
        let single_selection = select(0, 4, std::slice::from_ref(&latest));
        let single = preview.changes(&state, &single_selection).await.unwrap();
        let superseded = json!({ "change": single[0], "hash": latest, "pushPreview": single_selection["pushPreview"] });
        assert_eq!(
            preview.diff(&superseded).unwrap().before.as_ref(),
            Some(&first)
        );
        let range_selection = select(0, 5, &[latest.clone(), first.clone()]);
        let range = preview.changes(&state, &range_selection).await.unwrap();
        assert_eq!(single[0]["path"], range[0]["path"]);
        assert!(preview.diff(&superseded).is_err());
        assert!(preview.changes(&state, &single_selection).await.is_err());
        let previous = json!({ "change": range[0], "hash": latest, "pushPreview": range_selection["pushPreview"] });
        let request = preview.diff(&previous).unwrap();
        assert_eq!(request.before.as_ref(), Some(&parent));
        assert_eq!(request.after.as_ref(), Some(&latest));
        let retarget = |generation: u32, target: &str| {
            json!({
                "root": root, "source": "main", "remote": "team", "target": target, "targetGeneration": generation
            })
        };
        for (generation, target, expected) in [(1, "main", 3), (3, "release", 4), (5, "new", 5)] {
            let changed = preview
                .retarget(&state, &retarget(generation, target))
                .await
                .unwrap();
            assert_eq!(changed["commits"].as_array().unwrap().len(), expected);
            assert_eq!(changed["isNew"], target == "new");
            assert_eq!(changed["commits"][0]["hash"], latest);
            assert!(preview.diff(&previous).is_err());
        }
        let fresh = select(5, 1, std::slice::from_ref(&initial));
        let files = preview.changes(&state, &fresh).await.unwrap();
        let current =
            json!({ "change": files[0], "hash": initial, "pushPreview": fresh["pushPreview"] });
        // Superseded requests arriving in reverse order must not replace or clear the snapshot.
        for old in [retarget(4, "main"), retarget(2, "release")] {
            assert!(preview.retarget(&state, &old).await.is_err());
            assert!(preview.changes(&state, &range_selection).await.is_err());
            assert_eq!(
                preview.diff(&current).unwrap().before.as_deref(),
                Some(rebased_core::log::EMPTY_TREE)
            );
        }
        let (id, result) = state.dialogs.open(
            "ops.push",
            Some(dialog::submit_operation(|_| async {
                panic!("cancel must not submit")
            })),
        );
        dialog::call_core(&state, &id, "cancel", Value::Null)
            .await
            .unwrap();
        assert_eq!(result.await.unwrap(), None);
        assert_eq!(snapshot(), before);
    }

    // Both repositories are called project; both publish main -> team/release
    // to their own local bare. The active shell is deliberately A, never B.
    struct PushPair {
        _cleanup: test_support::Cleanup,
        state: AppState,
        a: PathBuf,
        b: PathBuf,
        bare_a: PathBuf,
        bare_b: PathBuf,
        writer: PathBuf,
    }
    impl PushPair {
        async fn new() -> Self {
            use test_support::{commit_all, git, write};
            let mut cleanup = test_support::Cleanup::new();
            let writer = cleanup.repo("push-writer");
            let base = cleanup.dir("push-pair").canonicalize().unwrap();
            let a = base.join("a/project");
            let b = base.join("b/project");
            let bare_a = base.join("a.git");
            let bare_b = base.join("b.git");
            let state = test_state();
            git(&writer, &["branch", "release"]);
            for (repo, bare, text) in [(&a, &bare_a, "neighbor"), (&b, &bare_b, "chosen")] {
                git(&writer, &["clone", "--bare", ".", bare.to_str().unwrap()]);
                git(
                    &base,
                    &[
                        "clone",
                        "-o",
                        "team",
                        bare.to_str().unwrap(),
                        repo.to_str().unwrap(),
                    ],
                );
                git(repo, &["config", "user.name", "Fixture"]);
                git(repo, &["config", "user.email", "fixture@example.com"]);
                git(repo, &["branch", "--set-upstream-to=team/release", "main"]);
                write(repo, "local.txt", text);
                commit_all(repo, "local");
                state.repos.open(repo).await.unwrap().unwrap();
            }
            state.set_active_root(Some(root_of(&a)));
            Self {
                _cleanup: cleanup,
                state,
                a,
                b,
                bare_a,
                bare_b,
                writer,
            }
        }

        fn enable_ambient_pushes(&self) {
            use test_support::git;
            git(&self.b, &["config", "push.followTags", "true"]);
            git(&self.b, &["config", "push.recurseSubmodules", "on-demand"]);
            git(&self.b, &["tag", "-a", "private", "-m", "not selected"]);
        }

        fn assert_scoped_push(&self) {
            assert_eq!(test_support::git(&self.bare_b, &["tag", "--list"]), "");
            let pushes: Vec<_> = self
                .state
                .executor
                .console_history()
                .into_iter()
                .filter(|line| line.text.contains("git push "))
                .collect();
            assert_eq!(pushes.len(), 1);
            assert!(pushes[0].text.contains("--no-follow-tags"));
            assert!(pushes[0].text.contains("--recurse-submodules=no"));
        }

        fn diverge(&self) -> String {
            use test_support::{commit_all, git, write};
            write(&self.writer, "peer.txt", "remote work");
            commit_all(&self.writer, "peer");
            git(
                &self.writer,
                &[
                    "push",
                    self.bare_b.to_str().unwrap(),
                    "HEAD:refs/heads/release",
                ],
            );
            git(&self.writer, &["rev-parse", "HEAD"])
        }
        async fn plan(&self, force: bool) -> (ReviewedPush, PushSpec) {
            let root = root_of(&self.b);
            let (props, previews) = prepare_push_dialog(
                &self.state,
                &[(root_of(&self.a), None), (root.clone(), None)],
            )
            .await
            .unwrap();
            let mut payload = json!({
                "repos":[{"root":root,"remote":"team","source":"main","target":"release","setUpstream":false}],
                "tags":"none", "runHooks":true
            });
            if force {
                payload["force"] = json!("lease");
            }
            let requests = reviewed_pushes(&previews, &payload).await.unwrap();
            assert_eq!(requests.len(), 1);
            let (review, spec, set_upstream, _) = requests.into_iter().next().unwrap();
            assert_eq!(props["repos"][1]["commits"][0]["hash"], spec.source);
            assert_eq!(spec.remote, "team");
            assert_eq!(spec.target, "release");
            assert_eq!(spec.force, force.then_some(PushForce::Lease));
            assert!(!spec.no_verify && !set_upstream && spec.tags.is_none());
            for (key, value) in [
                ("root", root_of(&self.writer)),
                ("source", "other".into()),
                ("target", "main".into()),
                ("remote", "origin".into()),
            ] {
                let mut bad = payload.clone();
                bad["repos"][0][key] = json!(value);
                assert!(reviewed_pushes(&previews, &bad).await.is_err());
            }
            payload["force"] = json!("force");
            assert!(reviewed_pushes(&previews, &payload).await.is_err());
            (review, spec)
        }

        fn neighbors(&self) -> (String, String, String, String, Vec<u8>, Vec<u8>) {
            use test_support::git;
            (
                git(&self.a, &["show-ref", "--head"]),
                git(&self.bare_a, &["show-ref", "--head"]),
                git(&self.bare_b, &["rev-parse", "refs/heads/main"]),
                git(&self.a, &["ls-files", "--stage"]),
                std::fs::read(self.a.join("local.txt")).unwrap(),
                std::fs::read(self.b.join(".git/config")).unwrap(),
            )
        }

        fn snapshot(&self) -> (String, String, String, String) {
            use test_support::git;
            (
                git(&self.b, &["show-ref", "--head"]),
                git(&self.bare_b, &["show-ref", "--head"]),
                git(&self.b, &["ls-files", "--stage"]),
                git(&self.b, &["status", "--porcelain"]),
            )
        }
    }

    #[tokio::test]
    async fn pull_refuses_ignored_bytes_before_fetch_and_preserves_sibling_refs_when_replaying() {
        use test_support::{commit_all, git, write};
        for rebase in [false, true] {
            let f = PushPair::new().await;
            let local = git(&f.b, &["rev-parse", "HEAD"]);
            git(&f.b, &["branch", "keep", "HEAD"]);
            git(&f.b, &["config", "rebase.updateRefs", "true"]);
            write(&f.writer, "local.conf", "upstream");
            commit_all(&f.writer, "track previously ignored path");
            let upstream = git(&f.writer, &["rev-parse", "HEAD"]);
            git(
                &f.bare_b,
                &[
                    "fetch",
                    f.writer.to_str().unwrap(),
                    "HEAD:refs/heads/release",
                ],
            );

            let (target, _) = pull_dialog_props(&f.state, &root_of(&f.b)).await.unwrap();
            let flags: &[&str] = if rebase { &["rebase"] } else { &[] };
            let payload =
                json!({"root":target.root,"remote":"team","branch":"release","options":flags});
            let (review, spec) = f.plan(false).await;
            write(&f.b, ".git/info/exclude", "local.conf\n");
            write(&f.b, "local.conf", "only local bytes");
            let before = f.snapshot();
            let neighbors = f.neighbors();
            let index = std::fs::read(f.b.join(".git/index")).unwrap();
            let remote = git(&f.bare_b, &["show-ref", "--head"]);
            let button = if rebase { "rebase" } else { "merge" };
            for error in [
                submit_pull(&f.state, &target, &payload).await.unwrap_err(),
                review
                    .recover(&f.state, &spec, Some(&json!({"button":button})))
                    .await
                    .unwrap_err(),
            ] {
                assert!(error.message.contains("ignored files"), "{error:?}");
            }
            assert_eq!(
                std::fs::read(f.b.join("local.conf")).unwrap(),
                b"only local bytes"
            );
            assert_eq!(std::fs::read(f.b.join(".git/index")).unwrap(), index);
            assert!(!f.b.join(".git/FETCH_HEAD").exists());
            assert_eq!(f.snapshot(), before);
            assert_eq!(f.neighbors(), neighbors);

            // A clean retry must still merge/replay the intended branch only.
            std::fs::rename(f.b.join("local.conf"), f.b.with_file_name("saved.conf")).unwrap();
            let result = submit_pull(&f.state, &target, &payload).await.unwrap();
            assert!(result.outcome.is_success(), "{result:?}");
            assert_eq!(git(&f.b, &["rev-parse", "refs/heads/keep"]), local);
            let parent = if rebase { "HEAD^" } else { "HEAD^2" };
            assert_eq!(git(&f.b, &["rev-parse", parent]), upstream);
            assert_eq!(std::fs::read(f.b.join("local.conf")).unwrap(), b"upstream");
            assert_eq!(std::fs::read(f.b.join("local.txt")).unwrap(), b"chosen");
            assert_eq!(git(&f.bare_b, &["show-ref", "--head"]), remote);
            assert_eq!(f.neighbors(), neighbors);
        }
    }

    #[tokio::test]
    async fn pull_autostash_cannot_hide_an_untracked_file_by_reverting_ignore_rules() {
        use test_support::{commit_all, git, write};
        for rebase in [false, true] {
            let f = PushPair::new().await;
            write(&f.writer, "secret.txt", "incoming");
            commit_all(&f.writer, "start tracking secret.txt");
            git(
                &f.bare_b,
                &[
                    "fetch",
                    f.writer.to_str().unwrap(),
                    "HEAD:refs/heads/release",
                ],
            );

            write(&f.b, ".gitignore", "secret.txt\n");
            commit_all(&f.b, "ignore local secret");
            write(&f.b, ".gitignore", "# locally visible\n");
            write(&f.b, "secret.txt", "only local copy");
            assert_eq!(
                git(&f.b, &["ls-files", "--others", "--exclude-standard"]).trim(),
                "secret.txt"
            );
            let (target, _) = pull_dialog_props(&f.state, &root_of(&f.b)).await.unwrap();
            let flags: &[&str] = if rebase { &["rebase"] } else { &[] };
            let payload =
                json!({"root":target.root,"remote":"team","branch":"release","options":flags});
            let (review, spec) = f.plan(false).await;
            let button = if rebase { "rebase" } else { "merge" };
            let before = f.snapshot();
            let neighbors = f.neighbors();
            let index = std::fs::read(f.b.join(".git/index")).unwrap();
            for error in [
                submit_pull(&f.state, &target, &payload).await.unwrap_err(),
                review
                    .recover(&f.state, &spec, Some(&json!({"button":button})))
                    .await
                    .unwrap_err(),
            ] {
                assert!(error.message.contains("untracked"), "{error:?}");
            }
            assert_eq!(
                std::fs::read(f.b.join("secret.txt")).unwrap(),
                b"only local copy"
            );
            assert_eq!(
                std::fs::read(f.b.join(".gitignore")).unwrap(),
                b"# locally visible\n"
            );
            assert_eq!(std::fs::read(f.b.join(".git/index")).unwrap(), index);
            assert!(!f.b.join(".git/FETCH_HEAD").exists());
            assert_eq!(f.snapshot(), before);
            assert_eq!(f.neighbors(), neighbors);

            // With only a dirty tracked file left, autostash is still available.
            std::fs::rename(f.b.join("secret.txt"), f.b.with_file_name("saved-secret")).unwrap();
            let result = submit_pull(&f.state, &target, &payload).await.unwrap();
            assert!(result.outcome.is_success(), "{result:?}");
            assert_eq!(std::fs::read(f.b.join("secret.txt")).unwrap(), b"incoming");
            assert_eq!(
                std::fs::read(f.b.join(".gitignore")).unwrap(),
                b"# locally visible\n"
            );
            assert_eq!(git(&f.b, &["stash", "list"]), "");
            assert_eq!(f.neighbors(), neighbors);
        }
    }

    #[tokio::test]
    async fn pull_rebase_protects_visible_untracked_path_from_intermediate_replay() {
        use test_support::{commit_all, git, write};
        let f = PushPair::new().await;
        write(&f.writer, ".gitignore", "secret\n");
        commit_all(&f.writer, "upstream starts ignoring secret");
        git(
            &f.bare_b,
            &[
                "fetch",
                f.writer.to_str().unwrap(),
                "HEAD:refs/heads/release",
            ],
        );
        write(&f.b, "secret", "tracked");
        commit_all(&f.b, "track old path");
        git(&f.b, &["mv", "secret", "archived"]);
        commit_all(&f.b, "move out of the way");
        write(&f.b, "secret", "irreplaceable");
        let (target, _) = pull_dialog_props(&f.state, &root_of(&f.b)).await.unwrap();
        let before = f.snapshot();
        let neighbor = f.neighbors();
        let payload =
            json!({"root":target.root,"remote":"team","branch":"release","options":["rebase"]});
        let error = submit_pull(&f.state, &target, &payload).await.unwrap_err();
        assert!(error.message.contains("untracked"), "{error:?}");
        assert_eq!(std::fs::read(f.b.join("secret")).unwrap(), b"irreplaceable");
        assert_eq!(std::fs::read(f.b.join("archived")).unwrap(), b"tracked");
        assert!(!f.b.join(".git/FETCH_HEAD").exists());
        assert_eq!(f.snapshot(), before);
        assert_eq!(f.neighbors(), neighbor);
    }

    #[tokio::test]
    async fn pull_bad_local_remote_keeps_both_clones_and_names_the_failure() {
        use test_support::{git, write};
        let f = PushPair::new().await;
        let missing = f.bare_b.with_file_name("missing-team.git");
        git(
            &f.b,
            &["remote", "set-url", "team", missing.to_str().unwrap()],
        );
        write(&f.b, "local.txt", "staged");
        git(&f.b, &["add", "local.txt"]);
        write(&f.b, "local.txt", "unsaved");
        let (target, props) = pull_dialog_props(&f.state, &root_of(&f.b)).await.unwrap();
        let before = f.snapshot();
        let neighbor = f.neighbors();
        let error = submit_pull(
            &f.state,
            &target,
            &json!({
                "root": target.root, "remote": props["defaultRemote"][&target.root],
                "branch": props["defaultBranch"][&target.root], "options":[]
            }),
        )
        .await
        .unwrap_err();
        assert!(error.message.contains("missing-team.git"), "{error:?}");
        assert_eq!(before, f.snapshot());
        assert_eq!(neighbor, f.neighbors());
        assert_eq!(std::fs::read(f.b.join("local.txt")).unwrap(), b"unsaved");
        assert_eq!(git(&f.b, &["show", ":local.txt"]), "staged");
    }

    #[tokio::test]
    async fn update_dialog_integrates_only_the_configured_upstream_when_names_collide() {
        use test_support::git;
        for method in ["rebase", "merge"] {
            let f = PushPair::new().await;
            git(&f.b, &["tag", "main", "team/release"]);
            git(&f.b, &["branch", "team/release", "HEAD"]);
            git(&f.b, &["config", "rebase.updateRefs", "true"]);
            git(&f.b, &["config", "fetch.pruneTags", "true"]);
            git(&f.b, &["config", "remote.team.followRemoteHEAD", "always"]);
            let (review, props) = update_project_preview(&f.state, &root_of(&f.b))
                .await
                .unwrap();
            assert_eq!(props["branch"], "main");
            assert_eq!(props["upstream"], "refs/remotes/team/release");
            let local = git(&f.b, &["rev-parse", "HEAD"]);
            let peer = f.diverge();
            git(&f.bare_b, &["tag", "ambient", "refs/heads/release"]);
            git(&f.bare_b, &["symbolic-ref", "HEAD", "refs/heads/release"]);
            let neighbors = f.neighbors();
            let remote = git(&f.bare_b, &["show-ref", "--head"]);
            let result = review
                .submit(&f.state, &json!({"method":method,"saveChanges":"stash"}))
                .await
                .unwrap();
            assert!(result.outcome.is_success(), "{result:?}");
            assert_eq!(result.commits, 1);
            assert_eq!(result.files, 1);
            assert!(update_notice(&review.root, &result).is_none());
            assert_eq!(
                git(&f.b, &["symbolic-ref", "HEAD"]).trim(),
                "refs/heads/main"
            );
            assert_eq!(git(&f.b, &["rev-parse", "refs/remotes/team/release"]), peer);
            assert_eq!(git(&f.b, &["rev-parse", "refs/heads/team/release"]), local);
            assert_eq!(
                git(&f.b, &["symbolic-ref", "refs/remotes/team/HEAD"]).trim(),
                "refs/remotes/team/main"
            );
            assert_eq!(git(&f.b, &["tag", "--list"]).trim(), "main");
            assert!(f.state.executor.console_history().iter().any(|line| {
                line.text.contains(" fetch ")
                    && line.text.contains("--no-prune-tags")
                    && line.text.contains("remote.team.followRemoteHEAD=never")
            }));
            let parents = git(&f.b, &["show", "-s", "--format=%P", "HEAD"]);
            if method == "merge" {
                assert_eq!(parents.trim(), format!("{} {}", local.trim(), peer.trim()));
            } else {
                assert_eq!(parents, peer);
            }
            assert_eq!(git(&f.b, &["status", "--porcelain"]), "");
            assert_eq!(std::fs::read(f.b.join("peer.txt")).unwrap(), b"remote work");
            assert_eq!(std::fs::read(f.b.join("local.txt")).unwrap(), b"chosen");
            assert_eq!(neighbors, f.neighbors());
            assert_eq!(git(&f.bare_b, &["show-ref", "--head"]), remote);
        }
    }

    #[tokio::test]
    async fn update_dialog_refuses_switch_or_retarget_before_fetch() {
        use test_support::git;
        for branch_switch in [false, true] {
            let f = PushPair::new().await;
            let (review, _) = update_project_preview(&f.state, &root_of(&f.b))
                .await
                .unwrap();
            f.diverge();
            if branch_switch {
                git(&f.b, &["switch", "-c", "other"]);
                git(&f.b, &["branch", "-u", "team/release"]);
            } else {
                git(&f.b, &["branch", "-u", "team/main"]);
            }
            let before = f.snapshot();
            let neighbors = f.neighbors();
            f.state.executor.clear_console();
            let error = review
                .submit(&f.state, &json!({"method":"merge","saveChanges":"stash"}))
                .await
                .unwrap_err();
            assert!(error.message.contains("Update target changed"), "{error:?}");
            assert_eq!(before, f.snapshot());
            assert_eq!(neighbors, f.neighbors());
            assert!(!f
                .state
                .executor
                .console_history()
                .iter()
                .any(|line| line.text.contains(" fetch ")));
        }
    }

    #[tokio::test]
    async fn update_notice_distinguishes_restored_edits_from_restore_conflict() {
        use test_support::{git, write};
        for conflict in [false, true] {
            let f = PushPair::new().await;
            write(&f.b, "a.txt", "local uncommitted\n");
            if conflict {
                write(&f.writer, "a.txt", "peer edit\n");
            }
            let (review, _) = update_project_preview(&f.state, &root_of(&f.b))
                .await
                .unwrap();
            let peer = f.diverge();
            let neighbors = f.neighbors();
            let result = review
                .submit(&f.state, &json!({"method":"rebase","saveChanges":"stash"}))
                .await
                .unwrap();
            assert!(result.outcome.is_success(), "{result:?}");
            assert!(result.saved_changes_kept);
            let (error, message) = update_notice(&review.root, &result).unwrap();
            let oid = git(&f.b, &["rev-parse", "refs/stash"]);
            assert_eq!(error, conflict, "{message}");
            assert!(
                message.contains(&review.root) && message.contains(oid.trim()),
                "{message}"
            );
            assert_eq!(git(&f.b, &["rev-parse", "HEAD^"]), peer);
            assert_eq!(
                git(&f.b, &["show", "refs/stash:a.txt"]),
                "local uncommitted\n"
            );
            if conflict {
                assert!(
                    message.contains("Update completed")
                        && message.contains("Could not fully restore"),
                    "{message}"
                );
                assert_eq!(
                    git(&f.b, &["diff", "--name-only", "--diff-filter=U"]),
                    "a.txt\n"
                );
            } else {
                assert!(
                    message.contains("Local changes restored") && message.contains("retained"),
                    "{message}"
                );
                assert_eq!(
                    std::fs::read(f.b.join("a.txt")).unwrap(),
                    b"local uncommitted\n"
                );
                assert_eq!(git(&f.b, &["show", ":a.txt"]), "hello\n");
            }
            assert_eq!(neighbors, f.neighbors());
        }
    }

    #[tokio::test]
    async fn push_tag_confirms_one_object_and_one_remote_without_following_other_tags() {
        if !test_support::isolated(
            "handlers::ops::tests::push_tag_confirms_one_object_and_one_remote_without_following_other_tags",
        ) {
            return;
        }
        use crate::handlers::log::TagPush;
        use test_support::git;
        for annotated in [true, false] {
            let f = PushPair::new().await;
            f.enable_ambient_pushes();
            let repo = &f.b;
            git(&f.a, &["tag", "topic"]);
            git(repo, &["branch", "topic", "HEAD^"]);
            if annotated {
                git(repo, &["tag", "-a", "topic", "-m", "public"]);
            } else {
                git(repo, &["tag", "topic"]);
            }
            git(repo, &["config", "remote.team.mirror", "true"]);
            let run = |args: &[&str]| git(repo, args).trim().to_owned();
            let head = run(&["rev-parse", "HEAD"]);
            let object = run(&["rev-parse", "refs/tags/topic"]);
            assert_eq!(head == object, !annotated);
            let request = json!({"type":"tag", "root":root_of(repo), "name":"topic",
                "currentBranch":"main", "expectedHead":head, "expectedHash":head});
            let review = TagPush::read(&f.state, &request, None).await.unwrap();
            let props = review.props();
            let details = props["details"].as_str().unwrap();
            for expected in [
                root_of(repo).as_str(),
                "team → refs/tags/topic",
                &object,
                &head,
            ] {
                assert!(details.contains(expected), "{details}");
            }
            assert!(!details.contains(f.bare_b.to_str().unwrap()));
            assert_eq!(props["buttons"][0]["id"], "Cancel");
            assert_eq!(props["buttons"][0]["primary"], true);
            let before = f.snapshot();
            let neighbors = f.neighbors();
            for cancel in [
                None,
                Some(json!({"button":"Cancel"})),
                Some(json!({"button":"force"})),
            ] {
                assert!(!review.finish(&f.state, cancel.as_ref()).await.unwrap());
            }
            for (key, value) in [
                ("roots", json!([root_of(&f.a), root_of(repo)])),
                ("expectedHash", json!(run(&["rev-parse", "HEAD^"]))),
                ("name", json!("topic^")),
                ("type", json!("local")),
                ("root", Value::Null),
            ] {
                let mut bad = request.clone();
                bad[key] = value;
                assert!(TagPush::read(&f.state, &bad, None).await.is_err());
            }
            assert_eq!(before, f.snapshot());
            let push = json!({"button":"Push"});
            assert!(review.finish(&f.state, Some(&push)).await.unwrap());
            assert_eq!(git(&f.bare_b, &["tag", "--list"]), "topic\n");
            assert_eq!(
                git(&f.bare_b, &["rev-parse", "refs/tags/topic"]).trim(),
                object
            );
            let refs = git(&f.bare_b, &["show-ref", "--heads"]);
            assert_eq!(
                refs.lines().collect::<Vec<_>>(),
                before
                    .1
                    .lines()
                    .filter(|s| s.contains(" refs/heads/"))
                    .collect::<Vec<_>>()
            );
            let after = f.snapshot();
            assert_eq!((before.0, before.2, before.3), (after.0, after.2, after.3));
            assert_eq!(neighbors, f.neighbors());
        }
    }

    #[tokio::test]
    async fn push_tag_rejects_same_commit_reannotation_and_endpoint_changes_then_remote_refusal() {
        if !test_support::isolated(
            "handlers::ops::tests::push_tag_rejects_same_commit_reannotation_and_endpoint_changes_then_remote_refusal",
        ) {
            return;
        }
        use crate::handlers::log::TagPush;
        use test_support::git;
        let f = PushPair::new().await;
        let repo = &f.b;
        let head = git(repo, &["rev-parse", "HEAD"]);
        let request = json!({"type":"tag", "root":root_of(repo), "name":"topic",
            "currentBranch":"main", "expectedHead":head.trim(), "expectedHash":head.trim()});
        let push = json!({"button":"Push"});
        git(&f.bare_b, &["tag", "topic", "refs/heads/main"]);
        git(repo, &["tag", "-a", "topic", "-m", "first"]);
        let original = TagPush::read(&f.state, &request, None).await.unwrap();
        git(repo, &["tag", "-f", "-a", "topic", "-m", "replacement"]);
        let before = f.snapshot();
        let neighbors = f.neighbors();
        assert!(original.finish(&f.state, Some(&push)).await.is_err());
        let review = TagPush::read(&f.state, &request, None).await.unwrap();
        git(
            repo,
            &["config", "remote.team.pushurl", f.bare_a.to_str().unwrap()],
        );
        assert!(review.finish(&f.state, Some(&push)).await.is_err());
        git(
            repo,
            &[
                "config",
                "--add",
                "remote.team.pushurl",
                f.bare_b.to_str().unwrap(),
            ],
        );
        assert!(TagPush::read(&f.state, &request, None).await.is_err());
        git(repo, &["config", "--unset-all", "remote.team.pushurl"]);
        let err = review.finish(&f.state, Some(&push)).await.unwrap_err();
        assert!(
            err.message.contains("team/refs/tags/topic"),
            "{}",
            err.message
        );
        assert!(!err.message.contains(f.bare_b.to_str().unwrap()));
        assert_eq!(before, f.snapshot());
        assert_eq!(neighbors, f.neighbors());
    }

    #[tokio::test]
    async fn push_dialog_tags_modes_publish_only_the_checked_repository_and_intended_refs() {
        if !test_support::isolated(
            "handlers::ops::tests::push_dialog_tags_modes_publish_only_the_checked_repository_and_intended_refs",
        ) {
            return;
        }
        use test_support::{commit_all, git, write};
        for (mode, expected, names) in [
            ("none", None, ""),
            ("current", Some(PushTags::Current), "reachable\n"),
            ("all", Some(PushTags::All), "light\nreachable\nside-only\n"),
        ] {
            let f = PushPair::new().await;
            let repo = &f.b;
            git(&f.a, &["tag", "-a", "reachable", "-m", "not checked"]);
            git(repo, &["tag", "-a", "reachable", "-m", "selected"]);
            git(repo, &["tag", "light"]);
            git(repo, &["checkout", "-b", "side", "HEAD^"]);
            write(repo, "side.txt", "unrelated\n");
            commit_all(repo, "private work");
            git(repo, &["tag", "-a", "side-only", "-m", "not reachable"]);
            git(repo, &["checkout", "main"]);
            // An ambient true must not opt the user in; false must not prevent an explicit choice.
            git(
                repo,
                &[
                    "config",
                    "push.followTags",
                    if mode == "none" { "true" } else { "false" },
                ],
            );
            let before = f.neighbors();
            let local = || {
                (
                    git(repo, &["show-ref", "--head", "--heads", "--tags"]),
                    std::fs::read(repo.join(".git/index")).unwrap(),
                    std::fs::read(repo.join("local.txt")).unwrap(),
                )
            };
            let snapshot = local();
            let (props, previews) =
                prepare_push_dialog(&f.state, &[(root_of(&f.a), None), (root_of(repo), None)])
                    .await
                    .unwrap();
            assert_eq!(props["tagsMode"], "none");
            let payload = json!({
                "repos": [{"root": root_of(repo), "source": "main", "remote": "team",
                    "target": "release", "count": 1, "setUpstream": false, "isNew": false}],
                "tags": mode, "runHooks": true
            });
            let requests = reviewed_pushes(&previews, &payload).await.unwrap();
            assert_eq!(requests.len(), 1);
            let (review, spec, upstream, count) = requests.into_iter().next().unwrap();
            assert_eq!(spec.tags, expected);
            assert_eq!(count, 1);
            assert!(!upstream && !spec.no_verify && spec.force.is_none());
            let outcome = review.start(&f.state, &spec).await.unwrap();
            assert!(outcome.is_ok(), "{}", outcome.output);
            assert_eq!(git(&f.bare_b, &["tag", "--list"]), names);
            for name in names.lines() {
                let reference = format!("refs/tags/{name}");
                assert_eq!(
                    git(&f.bare_b, &["rev-parse", &reference]),
                    git(repo, &["rev-parse", &reference])
                );
            }
            assert_eq!(
                git(&f.bare_b, &["rev-parse", "refs/heads/release"]),
                git(repo, &["rev-parse", "HEAD"])
            );
            assert_eq!(
                git(
                    &f.bare_b,
                    &["for-each-ref", "--format=%(refname)", "refs/heads"]
                ),
                "refs/heads/main\nrefs/heads/release\n"
            );
            assert_eq!(before, f.neighbors());
            assert_eq!(snapshot, local());
        }
    }

    #[tokio::test]
    async fn push_dialog_primary_and_lease_publish_only_the_reviewed_sha_and_ref() {
        use test_support::git;
        for force in [false, true] {
            let f = PushPair::new().await;
            if force {
                f.diverge();
                git(&f.b, &["fetch", "team"]);
            }
            f.enable_ambient_pushes();
            let (review, spec) = f.plan(force).await;
            let before = f.neighbors();
            let oid = git(&f.b, &["rev-parse", "HEAD"]);
            let index = git(&f.b, &["ls-files", "--stage"]);
            let outcome = review.start(&f.state, &spec).await.unwrap();
            assert!(outcome.is_ok(), "{}", outcome.output);
            assert_eq!(git(&f.bare_b, &["rev-parse", "refs/heads/release"]), oid);
            assert_eq!(git(&f.b, &["rev-parse", "HEAD"]), oid);
            assert_eq!(git(&f.b, &["ls-files", "--stage"]), index);
            assert_eq!(git(&f.b, &["status", "--porcelain"]), "");
            assert_eq!(before, f.neighbors());
            f.assert_scoped_push();
        }
    }

    #[tokio::test]
    async fn push_rejected_requires_an_explicit_choice_and_unchanged_checkout() {
        use test_support::git;
        let f = PushPair::new().await;
        let (review, spec) = f.plan(false).await;
        f.diverge();
        let before = f.snapshot();
        let neighbors = f.neighbors();
        let first = review.start(&f.state, &spec).await.unwrap();
        let props = review.rejection(&f.state, &first).await.unwrap();
        assert_eq!(
            props,
            json!({"root":root_of(&f.b),"branch":"main","remote":"team","target":"release","hasMerges":false})
        );
        for choice in [None, Some(json!({"button":"other"}))] {
            assert!(review
                .recover(&f.state, &spec, choice.as_ref())
                .await
                .is_err());
            assert_eq!(f.snapshot(), before);
        }
        git(&f.b, &["switch", "-c", "other"]);
        let switched = f.snapshot();
        for button in ["merge", "rebase"] {
            assert!(review
                .recover(&f.state, &spec, Some(&json!({"button":button})))
                .await
                .is_err());
            assert_eq!(f.snapshot(), switched);
        }
        assert_eq!(f.neighbors(), neighbors);
        assert!(!f.b.join(".git/FETCH_HEAD").exists());
    }

    #[test]
    fn push_error_names_successful_roots_when_another_project_fails() {
        let results = [json!({"ok":true, "root":"/a/project"})];
        let error = push_progress_error(&results, "/b/project", invalid("Push rejected"));
        assert_eq!(
            error.message,
            "Already pushed: /a/project. Stopped at /b/project: Push rejected"
        );
    }

    #[tokio::test]
    async fn push_rejected_checks_idle_state_again_after_review_before_any_fetch() {
        use test_support::{commit_all, git, write};
        for marker in ["MERGE_HEAD", "rebase-merge", "unmerged"] {
            let f = PushPair::new().await;
            if marker == "unmerged" {
                git(&f.b, &["switch", "-c", "side", "team/release"]);
                write(&f.b, "local.txt", "different");
                commit_all(&f.b, "different");
                git(&f.b, &["switch", "main"]);
            }
            let (review, spec) = f.plan(false).await;
            f.diverge();
            let first = review.start(&f.state, &spec).await.unwrap();
            review.rejection(&f.state, &first).await.unwrap();
            let admin = f.b.join(".git");
            match marker {
                "MERGE_HEAD" => {
                    std::fs::write(admin.join(marker), format!("{}\n", review.tip)).unwrap()
                }
                "rebase-merge" => std::fs::create_dir(admin.join(marker)).unwrap(),
                _ => {
                    git(&f.b, &["read-tree", "-m", "team/release", "HEAD", "side"]);
                    assert!(!git(&f.b, &["ls-files", "-u"]).is_empty());
                }
            }
            let before = f.snapshot();
            f.state.executor.clear_console();
            for button in ["merge", "rebase"] {
                let error = review
                    .recover(&f.state, &spec, Some(&json!({"button":button})))
                    .await
                    .unwrap_err();
                assert!(
                    error.message.contains(marker) || error.message.contains("Unmerged entries"),
                    "{marker}: {error:?}"
                );
                assert_eq!(f.snapshot(), before);
                assert!(!admin.join("FETCH_HEAD").exists());
                assert!(!f
                    .state
                    .executor
                    .console_history()
                    .iter()
                    .any(|line| line.text.contains("git pull ")));
            }
        }
    }

    #[tokio::test]
    async fn push_rejected_integrates_only_the_reviewed_branch_then_retries_without_force() {
        use test_support::git;
        for button in ["merge", "rebase"] {
            let f = PushPair::new().await;
            f.enable_ambient_pushes();
            let (review, spec) = f.plan(button == "rebase").await;
            let peer = f.diverge();
            let neighbors = f.neighbors();
            let first = review.start(&f.state, &spec).await.unwrap();
            review.rejection(&f.state, &first).await.unwrap();
            f.state.executor.clear_console();
            let outcome = review
                .recover(&f.state, &spec, Some(&json!({"button":button})))
                .await
                .unwrap();
            assert!(outcome.is_ok());
            let head = git(&f.b, &["rev-parse", "HEAD"]);
            assert_eq!(git(&f.b, &["branch", "--show-current"]).trim(), "main");
            assert_eq!(git(&f.bare_b, &["rev-parse", "refs/heads/release"]), head);
            let parents = git(&f.b, &["show", "-s", "--format=%P", "HEAD"]);
            if button == "merge" {
                assert_eq!(parents.trim(), format!("{} {}", review.tip, peer.trim()));
            } else {
                assert_eq!(parents, peer);
            }
            assert_eq!(std::fs::read(f.b.join("peer.txt")).unwrap(), b"remote work");
            assert_eq!(std::fs::read(f.b.join("local.txt")).unwrap(), b"chosen");
            assert_eq!(git(&f.b, &["status", "--porcelain"]), "");
            assert_eq!(f.neighbors(), neighbors);
            let pushes: Vec<_> = f
                .state
                .executor
                .console_history()
                .into_iter()
                .filter(|l| l.text.contains("git push "))
                .collect();
            assert_eq!(pushes.len(), 1);
            assert!(!pushes[0].text.contains("--force"));
            f.assert_scoped_push();
        }
    }
    #[tokio::test]
    async fn push_entries_review_the_selected_local_ref_or_live_checkout_not_a_namesake() {
        use test_support::{commit_all, git, isolated, write};
        if !isolated("handlers::ops::tests::push_entries_review_the_selected_local_ref_or_live_checkout_not_a_namesake") {
            return;
        }
        let f = PushPair::new().await;
        for (dir, bare) in [(&f.a, &f.bare_a), (&f.b, &f.bare_b)] {
            git(
                dir,
                &[
                    "remote",
                    "set-url",
                    "team",
                    &format!("file://{}", bare.display()),
                ],
            );
            git(dir, &["switch", "-c", "topic", "refs/remotes/team/main"]);
            write(dir, "local.txt", &format!("topic {}", dir.display()));
            commit_all(dir, "topic only");
            git(dir, &["branch", "--set-upstream-to=team/main", "topic"]);
            git(dir, &["switch", "main"]);
            git(dir, &["tag", "topic", "refs/remotes/team/main"]);
        }
        let root = root_of(&f.b);
        let run = |args: &[&str]| git(&f.b, args).trim().to_owned();
        let main = run(&["rev-parse", "refs/heads/main"]);
        let topic = run(&["rev-parse", "refs/heads/topic"]);
        assert_ne!(topic, run(&["rev-parse", "refs/tags/topic"]));
        assert_ne!(topic, git(&f.a, &["rev-parse", "refs/heads/topic"]).trim());
        let repo = f.state.repos.get(&root).unwrap();
        repo.refresh_checked().await.unwrap();
        assert_eq!(repo.info().branch.as_deref(), Some("main"));
        let snapshot = || {
            (
                f.neighbors(),
                f.snapshot(),
                std::fs::read(f.b.join("local.txt")).unwrap(),
            )
        };
        let before = snapshot();
        for (source, target, oid, branch) in [
            ("topic", "main", &topic, Some("topic".to_owned())),
            ("main", "release", &main, None),
        ] {
            let (props, previews) = prepare_push_dialog(&f.state, &[(root.clone(), branch)])
                .await
                .unwrap();
            let rows = props["repos"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            let row = &rows[0];
            assert_eq!(row["root"], root);
            assert_eq!(row["source"], source);
            assert_eq!(row["remote"], "team");
            assert_eq!(row["target"], target);
            assert_eq!(row["commits"].as_array().unwrap().len(), 1);
            assert_eq!(row["commits"][0]["hash"], oid.as_str());
            let mut payload = json!({"repos":[{"root":root,"source":source,"remote":"team","target":target}],"tags":"none","runHooks":true});
            let requests = reviewed_pushes(&previews, &payload).await.unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(&requests[0].1.source, oid);
            payload["repos"][0]["target"] = json!("unreviewed");
            assert!(reviewed_pushes(&previews, &payload).await.is_err());
            // Dropping a preview is read-only, like cancelling from the dialog.
            assert_eq!(snapshot(), before);
        }
        // An external checkout can beat the UI's repository notification.
        run(&["symbolic-ref", "HEAD", "refs/heads/topic"]);
        let switched = snapshot();
        let (props, previews) = prepare_push_dialog(&f.state, &[(root.clone(), None)])
            .await
            .unwrap();
        assert_eq!(props["repos"][0]["source"], "topic");
        assert_eq!(props["repos"][0]["commits"][0]["hash"], topic);
        assert_eq!(snapshot(), switched);
        let requests = reviewed_pushes(
            &previews,
            &json!({"repos":[{"root":root,"source":"topic","remote":"team","target":"main"}]}),
        )
        .await
        .unwrap();
        let (plan, spec, _, _) = &requests[0];
        run(&["update-ref", "refs/heads/topic", &main, &topic]);
        let moved = snapshot();
        let error = plan.start(&f.state, spec).await.unwrap_err();
        assert_eq!(error.message, stale_push().message);
        assert_eq!(snapshot(), moved);
        assert!(!f
            .state
            .executor
            .console_history()
            .iter()
            .any(|line| line.text.contains("git push ")));
    }

    #[tokio::test]
    async fn push_dialog_refuses_unreviewed_lease_source_drift_and_redirected_remote() {
        use test_support::{commit_all, git, write};
        let f = PushPair::new().await;
        let root = root_of(&f.b);
        let (_, previews) = prepare_push_dialog(&f.state, &[(root.clone(), None)])
            .await
            .unwrap();
        let mut preview = previews.get(&root).unwrap().lock().await;
        let row = json!({"root":root,"source":"main","remote":"team","target":"new-target","targetGeneration":1});
        assert_eq!(
            preview.retarget(&f.state, &row).await.unwrap()["isNew"],
            true
        );
        drop(preview);
        let requests = reviewed_pushes(&previews, &json!({"repos":[row],"force":"lease"}))
            .await
            .unwrap();
        let (plan, spec, _, _) = &requests[0];
        let before = f.snapshot();
        assert!(plan.start(&f.state, spec).await.is_err());
        assert_eq!(f.snapshot(), before);
        let (plan, spec) = f.plan(false).await;
        write(&f.b, "new.txt", "later");
        commit_all(&f.b, "later");
        let advanced = f.snapshot();
        assert!(plan.start(&f.state, &spec).await.is_err());
        assert_eq!(f.snapshot(), advanced);
        let (plan, spec) = f.plan(false).await;
        git(
            &f.b,
            &[
                "remote",
                "set-url",
                "--push",
                "team",
                f.bare_a.to_str().unwrap(),
            ],
        );
        let neighbors = f.neighbors();
        assert!(plan.start(&f.state, &spec).await.is_err());
        assert_eq!(f.neighbors(), neighbors);
        assert_eq!(f.snapshot(), advanced);
    }

    #[tokio::test]
    async fn push_dialog_keeps_the_reviewed_lease_across_background_fetch() {
        use test_support::git;
        let f = PushPair::new().await;
        let (review, spec) = f.plan(true).await;
        let earlier = git(&f.b, &["rev-parse", "team/release"]);
        let remote = f.diverge();
        assert_ne!(remote, earlier);
        git(&f.b, &["fetch", "team"]);
        let outcome = review.start(&f.state, &spec).await.unwrap();
        assert_eq!(git(&f.bare_b, &["rev-parse", "refs/heads/release"]), remote);
        assert!(!outcome.is_ok());
    }
    #[tokio::test]
    async fn push_commits_validates_args_and_formats_rejection_errors() {
        let mut cleanup = test_support::Cleanup::new();
        let bare = cleanup.dir("ops-push-bare");
        test_support::git(&bare, &["init", "--bare", "-q", "-b", "main", "."]);

        let dir = cleanup.repo("ops-push-local");
        test_support::write(&dir, "a.txt", "base\n");
        test_support::commit_all(&dir, "base");
        test_support::git(&dir, &["remote", "add", "origin", bare.to_str().unwrap()]);
        test_support::git(&dir, &["push", "-u", "origin", "main", "-q"]);

        test_support::write(&dir, "a.txt", "next\n");
        test_support::commit_all(&dir, "local commit");

        let state = test_state();
        let root = dir.to_string_lossy().into_owned();

        state.repos.open(&dir).await.unwrap().unwrap();
        // Flag-like arguments are rejected before running git.
        for (remote, target, source) in [
            ("-upload-pack=evil", "main", "main"),
            ("origin", "--all", "main"),
            ("origin", "main", "--evil"),
        ] {
            let err = push_commits(&state, &root, remote, target, source)
                .await
                .unwrap_err();
            assert_eq!(err.code, "invalid", "{remote}/{target}/{source}");
        }

        // A tag of the same name cannot take over the branch's preview.
        test_support::git(&dir, &["tag", "main", "HEAD~2"]);
        assert!(
            push_commits(&state, &root, "origin", "main", "missing-branch")
                .await
                .is_err()
        );
        let (outgoing, is_new) = push_commits(&state, &root, "origin", "main", "main")
            .await
            .unwrap();
        assert!(!is_new);
        assert_eq!(outgoing.len(), 1);
        assert_eq!(outgoing[0]["subject"], "local commit");

        let (new_branch_commits, is_new_branch) =
            push_commits(&state, &root, "origin", "feature-new", "main")
                .await
                .unwrap();
        assert!(is_new_branch);
        assert_eq!(new_branch_commits.len(), 3);
        assert_eq!(new_branch_commits[0]["subject"], "local commit");

        let rejected = remote::PushOutcome {
            status: remote::PushStatus::Rejected,
            needs_update: true,
            refs: Vec::new(),
            output: "! [rejected] main -> main (fetch first)\n".into(),
            error: None,
        };
        assert!(push_error_message(&rejected).contains("fetch first"));
    }
}
