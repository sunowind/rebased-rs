//! The Branches tab: state building (`BranchesState`), the ref action
//! menus (port of `branchActions.ts` + the state parts of `branchesTab.ts`)
//! and all branch / tag actions (port of `branches.ts`).

use std::collections::HashSet;
use std::path::Path;

use rebased_types::branches::{
    ActionItem, BranchRef, BranchRefKind, BranchesRepo, BranchesSettings, BranchesState,
};
use rebased_types::{OngoingOperation, Ref, RefType};
use serde_json::json;

use crate::error::CoreError;
use crate::exec::GitExecutor;
use crate::git_args;
use crate::ops::engine::{
    self, checkout as git_checkout, current_branch, is_ancestor, list_refs, rev_parse,
    run_conflict_aware, validate_new_branch, with_smart_operation, CheckoutSpec, OperationOutcome,
    RunOptions, SmartPolicy, StashSaver,
};
use crate::ops::history;
use crate::ops::remote::{self, PushSpec};
use crate::ops::update::{self, CleanWorkingTreePolicy, UpdateMethodChoice};
use crate::ops::worktrees::{check_worktree_conflict, WorktreeConflict};
use crate::repo::Repository;
use crate::store::Store;

/// Ref submenu actions that are not plain branch commands (vendor ids).
pub const OPEN_WORKTREE: &str = "worktree.open";
pub const NEW_WORKTREE: &str = "worktree.create";

// ------------------------------------------------------------------ shortcuts

/// "Ctrl+Shift+K" → "⇧⌘K" on macOS, unchanged elsewhere (port of
/// `formatShortcutFor`).
pub fn shortcut(keys: &str, mac: bool) -> String {
    if !mac {
        return keys.to_string();
    }
    if keys == "Delete" {
        return "⌫".to_string();
    }
    if keys == "Ctrl+Space" {
        return "⌃Space".to_string();
    }
    let starts_with_modifier = ["Ctrl", "Alt", "Shift", "Cmd"]
        .iter()
        .any(|m| keys.starts_with(&format!("{m}+")));
    if !starts_with_modifier {
        return keys.to_string();
    }
    let mut parts: Vec<&str> = keys.split('+').collect();
    let key = parts.pop().unwrap_or("");
    let order = ["Ctrl", "Alt", "Shift", "Cmd"];
    parts.sort_by_key(|m| order.iter().position(|o| *o == *m).unwrap_or(usize::MAX));
    // On macOS ⌘ replaces Ctrl and is printed after ⌥ / ⇧.
    let mut printed: Vec<&str> = parts
        .iter()
        .copied()
        .filter(|m| *m != "Ctrl" && *m != "Cmd")
        .collect();
    printed.extend(
        parts
            .iter()
            .copied()
            .filter(|m| *m == "Ctrl" || *m == "Cmd"),
    );
    let glyph = |m: &str| match m {
        "Ctrl" | "Cmd" => "⌘".to_string(),
        "Alt" => "⌥".to_string(),
        "Shift" => "⇧".to_string(),
        other => other.to_string(),
    };
    let arrow = match key {
        "Up" => "↑",
        "Down" => "↓",
        "Left" => "←",
        "Right" => "→",
        other => other,
    };
    printed.iter().map(|m| glyph(m)).collect::<String>() + arrow
}

// ------------------------------------------------------------------ action model

fn sep() -> ActionItem {
    ActionItem {
        label: String::new(),
        icon: None,
        shortcut: None,
        action: None,
        separator: Some(true),
    }
}

fn item(label: &str, action: &str) -> ActionItem {
    ActionItem {
        label: label.to_string(),
        icon: None,
        shortcut: None,
        action: Some(action.to_string()),
        separator: None,
    }
}

fn item_icon(label: &str, icon: &str, action: &str) -> ActionItem {
    ActionItem {
        label: label.to_string(),
        icon: Some(icon.to_string()),
        shortcut: None,
        action: Some(action.to_string()),
        separator: None,
    }
}

fn item_shortcut(label: &str, keys: &str, mac: bool, action: &str) -> ActionItem {
    ActionItem {
        label: label.to_string(),
        icon: None,
        shortcut: Some(shortcut(keys, mac)),
        action: Some(action.to_string()),
        separator: None,
    }
}

/// Ongoing operation actions of the Branches list (Abort / Continue /
/// Skip).
pub fn ongoing_actions(op: OngoingOperation) -> Vec<ActionItem> {
    match op {
        OngoingOperation::Rebase => vec![
            item("Abort Rebase", "ideagittool.abortOperation"),
            item("Continue Rebase", "ideagittool.continueOperation"),
            item("Skip Commit", "ideagittool.skipCommit"),
        ],
        OngoingOperation::Merge => vec![item("Abort Merge", "ideagittool.abortOperation")],
        OngoingOperation::CherryPick => vec![
            item("Abort Cherry-Pick", "ideagittool.abortOperation"),
            item("Continue Cherry-Pick", "ideagittool.continueOperation"),
        ],
        OngoingOperation::Revert => vec![item("Abort Revert", "ideagittool.abortOperation")],
        _ => Vec::new(),
    }
}

/// Repository-independent actions; ongoing actions belong only to their own root.
pub fn top_action_model(mac: bool) -> Vec<ActionItem> {
    let mut items = vec![
        item_shortcut(
            "Update Project…",
            "Ctrl+T",
            mac,
            "ideagittool.updateProject",
        ),
        item_shortcut("Commit…", "Ctrl+K", mac, "ideagittool.commit"),
        item_shortcut("Push…", "Ctrl+Shift+K", mac, "ideagittool.push"),
        sep(),
    ];
    items.push(item_shortcut(
        "New Branch…",
        "Ctrl+Alt+N",
        mac,
        "ideagittool.createBranch",
    ));
    items.push(item(
        "Checkout Tag or Revision…",
        "ideagittool.checkoutTagOrRevision",
    ));
    clean_separators(items)
}

/// Context of one ref for its submenu.
#[derive(Debug, Clone)]
pub struct RefMenuContext {
    pub name: String,
    pub kind: BranchRefKind,
    /// The ref is the current branch.
    pub current: bool,
    pub upstream: Option<String>,
    /// The branch is checked out in another worktree.
    pub other_worktree: bool,
    /// Synchronous branch control: the actions run in every repository.
    pub sync: bool,
    pub mac: bool,
    /// Current branch of the repository (`None` in detached HEAD).
    pub current_branch: Option<String>,
}

impl Default for RefMenuContext {
    fn default() -> RefMenuContext {
        RefMenuContext {
            name: String::new(),
            kind: BranchRefKind::Local,
            current: false,
            upstream: None,
            other_worktree: false,
            sync: false,
            mac: false,
            current_branch: None,
        }
    }
}

/// Per-ref submenu (GitBranchPopupActions) with the labels of
/// GitBranchPopupActions; items that do not apply to the ref kind are left
/// out, like IntelliJ hides them.
pub fn ref_action_model(ctx: &RefMenuContext) -> Vec<ActionItem> {
    let cur = ctx.current_branch.clone();
    let current = ctx.kind == BranchRefKind::Local && ctx.current;
    let is_tag = ctx.kind == BranchRefKind::Tag;
    let namespace = if is_tag {
        "ideagittool.tag"
    } else {
        "ideagittool.branch"
    };
    let mut items: Vec<ActionItem> = Vec::new();
    if !current {
        items.push(item("Checkout", &format!("{namespace}.checkout")));
    }
    if ctx.other_worktree && !ctx.sync {
        items.push(item("Open Worktree…", OPEN_WORKTREE));
    }
    items.push(item_icon(
        &format!("New Branch from '{}'…", ctx.name),
        "general/add",
        "ideagittool.branch.newBranchFrom",
    ));
    if !current && !is_tag && cur.is_some() {
        items.push(item(
            &format!(
                "Checkout and Rebase onto '{}'",
                cur.clone().unwrap_or_default()
            ),
            "ideagittool.branch.checkoutAndRebase",
        ));
    }
    if ctx.kind == BranchRefKind::Local && !current && ctx.upstream.is_some() {
        items.push(item(
            "Checkout and Update",
            "ideagittool.branch.checkoutAndUpdate",
        ));
    }
    if !current && !ctx.other_worktree && !ctx.sync {
        items.push(item_icon(
            &format!("New Worktree from '{}'…", ctx.name),
            "general/add",
            NEW_WORKTREE,
        ));
    }
    items.push(sep());
    if !current && cur.is_some() {
        items.push(item(
            &format!("Compare with '{}'", cur.clone().unwrap_or_default()),
            "ideagittool.branch.compare",
        ));
    }
    items.push(item_icon(
        "Show Diff with Working Tree",
        "vcs/diff",
        "ideagittool.branch.showDiffWithWorkingTree",
    ));
    items.push(sep());
    if !current && cur.is_some() {
        items.push(item(
            &format!(
                "Rebase '{}' onto '{}'",
                cur.clone().unwrap_or_default(),
                ctx.name
            ),
            "ideagittool.branch.rebaseCurrentOnto",
        ));
        items.push(item_icon(
            &format!(
                "Merge '{}' into '{}'",
                ctx.name,
                cur.clone().unwrap_or_default()
            ),
            "vcs/merge",
            if is_tag {
                "ideagittool.tag.mergeIntoCurrent"
            } else {
                "ideagittool.branch.mergeIntoCurrent"
            },
        ));
    }
    items.push(sep());
    if ctx.kind == BranchRefKind::Local {
        if ctx.upstream.is_some() || current {
            items.push(item_icon(
                "Update",
                "vcs/update",
                "ideagittool.branch.update",
            ));
        }
        items.push(item_shortcut(
            "Push…",
            "Ctrl+Shift+K",
            ctx.mac,
            "ideagittool.branch.push",
        ));
        items.push(item(
            &match &ctx.upstream {
                Some(upstream) => format!("Tracked Branch '{upstream}'…"),
                None => "Set Tracked Branch…".to_string(),
            },
            "ideagittool.branch.trackRemote",
        ));
    }
    if ctx.kind == BranchRefKind::Remote && cur.is_some() {
        items.push(item(
            &format!(
                "Pull into '{}' Using Rebase",
                cur.clone().unwrap_or_default()
            ),
            "ideagittool.branch.pullRebase",
        ));
        items.push(item(
            &format!(
                "Pull into '{}' Using Merge",
                cur.clone().unwrap_or_default()
            ),
            "ideagittool.branch.pullMerge",
        ));
    }
    items.push(sep());
    if is_tag {
        items.push(item_icon("Push Tag", "vcs/push", "ideagittool.tag.push"));
    }
    items.push(sep());
    if ctx.kind == BranchRefKind::Local {
        items.push(ActionItem {
            label: "Rename…".to_string(),
            icon: None,
            shortcut: Some("F2".to_string()),
            action: Some("ideagittool.branch.rename".to_string()),
            separator: None,
        });
    }
    if !current {
        items.push(ActionItem {
            label: "Delete".to_string(),
            icon: Some("general/delete".to_string()),
            shortcut: Some(if ctx.mac {
                "⌫".to_string()
            } else {
                "Delete".to_string()
            }),
            action: Some(format!("{namespace}.delete")),
            separator: None,
        });
    }
    clean_separators(items)
}

/// Drops leading, trailing and doubled separators.
pub fn clean_separators(items: Vec<ActionItem>) -> Vec<ActionItem> {
    let mut out: Vec<ActionItem> = Vec::new();
    for it in items {
        if it.separator == Some(true)
            && (out.is_empty()
                || out
                    .last()
                    .map(|l| l.separator == Some(true))
                    .unwrap_or(false))
        {
            continue;
        }
        out.push(it);
    }
    while out
        .last()
        .map(|l| l.separator == Some(true))
        .unwrap_or(false)
    {
        out.pop();
    }
    out
}

// ------------------------------------------------------------------ state

/// Recently checked out local branches, from the HEAD reflog ("checkout:
/// moving from A to B"), merged with the persisted Store list.
pub async fn recent_branches(
    exec: &GitExecutor,
    root: &Path,
    limit: usize,
    store: Option<&Store>,
) -> Result<Vec<String>, CoreError> {
    let out = exec
        .run_with(
            Some(root),
            &["reflog", "show", "--format=%gs", "-n", "300", "HEAD", "--"],
            crate::exec::ExecOptions {
                quiet: true,
                allow_failure: true,
                ..Default::default()
            },
        )
        .await;
    let refs = list_refs(exec, root, &Default::default()).await?;
    let local_names: HashSet<String> = refs
        .iter()
        .filter(|r| r.ref_type == RefType::Local)
        .map(|r| r.name.clone())
        .collect();
    let current = current_branch(exec, root).await;
    let mut seen: Vec<String> = Vec::new();
    let log = match out {
        Ok(o) if o.exit_code == 0 => o.stdout_utf8(),
        _ => String::new(),
    };
    for line in log.lines() {
        // "checkout: moving from A to B"
        let rest = line
            .strip_prefix("checkout: moving from ")
            .and_then(|r| r.split_once(" to "));
        let Some((from, to)) = rest else { continue };
        for b in [to, from] {
            if Some(b) == current.as_deref() || seen.iter().any(|s| s == b) {
                continue;
            }
            if local_names.contains(b) {
                seen.push(b.to_string());
            }
        }
        if seen.len() >= limit {
            break;
        }
    }
    // The persisted list (updated by every checkout through this service)
    // adds branches whose reflog entries have rotated out.
    if let Some(store) = store {
        if let Ok(Some(value)) = store.get_kv(&recent_kv_key(root)) {
            if let Some(list) = value.as_array() {
                for name in list.iter().filter_map(|v| v.as_str()) {
                    if seen.len() >= limit {
                        break;
                    }
                    if Some(name) == current.as_deref()
                        || seen.iter().any(|s| s == name)
                        || !local_names.contains(name)
                    {
                        continue;
                    }
                    seen.push(name.to_string());
                }
            }
        }
    }
    Ok(seen)
}

/// KV key of the persisted checkout history of one repository.
pub fn recent_kv_key(root: &Path) -> String {
    format!("recentBranches:{}", root.to_string_lossy())
}

/// Records a checkout into the Store KV checkout history.
pub async fn record_checkout(store: Option<&Store>, root: &Path, branch: &str) {
    let Some(store) = store else { return };
    let key = recent_kv_key(root);
    let mut list: Vec<String> = store
        .get_kv(&key)
        .ok()
        .flatten()
        .and_then(|v| {
            v.as_array().map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
        })
        .unwrap_or_default();
    list.retain(|b| b != branch);
    list.insert(0, branch.to_string());
    list.truncate(20);
    let _ = store.set_kv(&key, json!(list));
}

fn to_branch_ref(reference: &Ref) -> BranchRef {
    BranchRef {
        name: reference.name.clone(),
        full_name: reference.full_name.clone(),
        hash: Some(reference.hash.clone()),
        ref_type: match reference.ref_type {
            RefType::Local => BranchRefKind::Local,
            RefType::Remote => BranchRefKind::Remote,
            _ => BranchRefKind::Tag,
        },
        current: reference.current,
        favorite: reference.favorite,
        ahead: reference.ahead,
        behind: reference.behind,
        upstream: reference.upstream.clone(),
        remote: reference.remote.clone(),
    }
}

/// Builds the full Branches tab state over the (already refreshed)
/// repositories: per-repo rows, the common-branches intersection for
/// synchronous control, the top actions and the settings.
pub async fn branches_state(
    exec: &GitExecutor,
    repos: &[std::sync::Arc<Repository>],
    settings: BranchesSettings,
    store: Option<&Store>,
    mac: bool,
) -> Result<BranchesState, CoreError> {
    let sync = repos.len() > 1 && settings.sync_control;
    let mut rows: Vec<BranchesRepo> = Vec::new();
    for repo in repos {
        let info = repo.info();
        let recent = recent_branches(exec, repo.root(), 5, store).await?;
        let refs: Vec<BranchRef> = repo
            .refs()
            .iter()
            .filter(|r| !matches!(r.ref_type, RefType::Head | RefType::Stash))
            .map(to_branch_ref)
            .collect();
        let operation = repo.detect_operation();
        let rebase_abort_token =
            crate::commit::rebase_snapshot(repo, &info).map(|(_, token)| token);
        let mut actions = ongoing_actions(operation);
        if !repo.status().conflicts.is_empty() {
            for action in &mut actions {
                if action.action.as_deref() == Some("ideagittool.continueOperation") {
                    *action = item("Resolve Conflicts…", "ideagittool.resolveConflicts");
                }
            }
        }
        if operation == OngoingOperation::Rebase && rebase_abort_token.is_none() {
            actions.retain(|a| a.action.as_deref() == Some("ideagittool.resolveConflicts"));
        }
        rows.push(BranchesRepo {
            root: repo.root().to_string_lossy().into_owned(),
            name: repo.name().to_string(),
            branch: info.branch.clone(),
            head_hash: info.head_hash.clone(),
            operation,
            operation_actions: (!actions.is_empty()).then_some(actions),
            rebase_abort_token,
            recent,
            refs,
        });
    }
    // Synchronous branch control: refs present in every repository.
    let mut common: Vec<BranchRef> = Vec::new();
    if sync && !rows.is_empty() {
        let has = |repo: &BranchesRepo, reference: &BranchRef| {
            repo.refs
                .iter()
                .any(|x| x.ref_type == reference.ref_type && x.name == reference.name)
        };
        common = rows[0]
            .refs
            .iter()
            .filter(|r| rows.iter().all(|repo| has(repo, r)))
            .map(|r| BranchRef {
                hash: None,
                current: if r.ref_type == BranchRefKind::Local {
                    Some(rows.iter().all(|repo| repo.branch == Some(r.name.clone())))
                } else {
                    r.current
                },
                favorite: Some(rows.iter().all(|repo| {
                    repo.refs
                        .iter()
                        .any(|x| x.full_name == r.full_name && x.favorite.unwrap_or(false))
                })),
                ahead: None,
                behind: None,
                ..r.clone()
            })
            .collect();
    }
    Ok(BranchesState {
        mac,
        repos: rows,
        sync,
        common,
        top: top_action_model(mac),
        settings,
        fetching: false,
    })
}

/// Resolves a [`RefMenuContext`] for one ref of one repository (the
/// submenu of the Branches tab).
pub async fn ref_actions(
    exec: &GitExecutor,
    root: &Path,
    name: &str,
    kind: BranchRefKind,
    sync: bool,
    mac: bool,
) -> Result<Vec<ActionItem>, CoreError> {
    let refs = list_refs(exec, root, &Default::default()).await?;
    let reference = refs.iter().find(|r| {
        r.name == name
            && match kind {
                BranchRefKind::Local => r.ref_type == RefType::Local,
                BranchRefKind::Remote => r.ref_type == RefType::Remote,
                BranchRefKind::Tag => r.ref_type == RefType::Tag,
            }
    });
    let Some(reference) = reference else {
        return Err(CoreError::NotFound(format!(
            "{} {name} not found",
            if kind == BranchRefKind::Tag {
                "Tag"
            } else {
                "Branch"
            }
        )));
    };
    let current_branch_name = current_branch(exec, root).await;
    let current = kind == BranchRefKind::Local && reference.current.unwrap_or(false);
    let other_worktree = if kind == BranchRefKind::Local && !sync {
        crate::ops::worktrees::worktree_of_branch(exec, root, name)
            .await
            .is_some()
    } else {
        false
    };
    Ok(ref_action_model(&RefMenuContext {
        name: name.to_string(),
        kind,
        current,
        upstream: reference.upstream.clone(),
        other_worktree,
        sync,
        mac,
        current_branch: current_branch_name,
    }))
}

// ------------------------------------------------------------------ branch actions

/// What to do when a remote branch's local counterpart has commits that do
/// not exist in the remote (the host asks, like the reference dialog).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteDivergence {
    /// Return [`CheckoutRefOutcome::Diverged`] so the host can ask.
    Fail,
    /// Rebase the local branch onto the remote one.
    RebaseLocalOnto,
    /// Recreate the tracking branch, dropping the local commits.
    DropLocal,
}

/// Options of [`checkout_ref`].
pub struct CheckoutRefOptions {
    /// Divergence policy for a remote branch with a diverged local
    /// counterpart.
    pub divergence: Option<RemoteDivergence>,
    /// How local changes blocking the checkout are handled.
    pub smart_policy: SmartPolicy,
    /// Proceed although the branch is checked out in another worktree
    /// (`--ignore-other-worktrees`).
    pub ignore_other_worktrees: bool,
}

impl Default for CheckoutRefOptions {
    fn default() -> CheckoutRefOptions {
        CheckoutRefOptions {
            divergence: None,
            smart_policy: SmartPolicy::Smart,
            ignore_other_worktrees: false,
        }
    }
}

/// Result of [`checkout_ref`].
#[derive(Debug, Clone)]
pub enum CheckoutRefOutcome {
    Outcome(OperationOutcome),
    /// The local branch diverged from its remote counterpart: the host
    /// offers Rebase / Drop Local Commits.
    Diverged {
        local: String,
        remote: String,
    },
    /// The branch is checked out in another worktree; the host offers
    /// Checkout Anyway / Open Existing.
    WorktreeConflict {
        path: String,
    },
}

/// Checkout of a ref (branch / remote branch / tag), port of the reference
/// `checkoutRef`: a remote branch gets (or reuses) a tracking local branch
/// with the same name, a local branch behind its remote is fast-forwarded,
/// and a diverged one needs the [`RemoteDivergence`] decision.
pub async fn checkout_ref(
    exec: &GitExecutor,
    root: &Path,
    name: &str,
    kind: BranchRefKind,
    options: &CheckoutRefOptions,
    store: Option<&Store>,
) -> Result<CheckoutRefOutcome, CoreError> {
    git_args::positional(name)?;
    let refs = list_refs(exec, root, &Default::default()).await?;
    let reference = refs.iter().find(|r| {
        r.name == name
            && match kind {
                BranchRefKind::Local => r.ref_type == RefType::Local,
                BranchRefKind::Remote => r.ref_type == RefType::Remote,
                BranchRefKind::Tag => r.ref_type == RefType::Tag,
            }
    });
    let mut target = name.to_string();
    let mut spec = CheckoutSpec::default();
    let mut label = name.to_string();
    if let Some(reference) =
        reference.filter(|r| kind == BranchRefKind::Remote && r.ref_type == RefType::Remote)
    {
        let remote = reference.remote.clone().unwrap_or_default();
        let local_name = name[remote.len() + 1..].to_string();
        git_args::positional(&local_name)?;
        let local = refs
            .iter()
            .find(|r| r.ref_type == RefType::Local && r.name == local_name);
        match local {
            None => {
                // A remote branch checkout creates a tracking local branch.
                spec.new_branch = Some(local_name.clone());
                spec.track = Some(true);
                label = local_name;
            }
            Some(local) if local.hash != reference.hash => {
                if !is_ancestor(exec, root, &local.hash, &reference.hash).await {
                    // The local branch has commits the remote lacks.
                    match options.divergence.unwrap_or(RemoteDivergence::Fail) {
                        RemoteDivergence::Fail => {
                            return Ok(CheckoutRefOutcome::Diverged {
                                local: local_name,
                                remote: name.to_string(),
                            })
                        }
                        RemoteDivergence::RebaseLocalOnto => {
                            // Check out the local branch (plain smart
                            // checkout), then rebase it onto the remote
                            // one.
                            let mut local_saver = StashSaver::new(true);
                            let run_opts = RunOptions::default();
                            let local_target = local_name.clone();
                            let local_outcome = with_smart_operation(
                                exec,
                                root,
                                options.smart_policy,
                                |force| {
                                    let run_opts = run_opts.clone();
                                    let local_target = local_target.clone();
                                    async move {
                                        let spec = CheckoutSpec {
                                            force,
                                            ..Default::default()
                                        };
                                        git_checkout(exec, root, &local_target, &spec, &run_opts)
                                            .await
                                    }
                                },
                                &mut local_saver,
                            )
                            .await?;
                            if !local_outcome.is_success() {
                                return Ok(CheckoutRefOutcome::Outcome(local_outcome));
                            }
                            record_checkout(store, root, &local_name).await;
                            let mut rebase_saver = StashSaver::new(true);
                            let rebased = history::rebase_branch(
                                exec,
                                root,
                                name,
                                &history::RebaseBranchOptions::default(),
                                &mut rebase_saver,
                            )
                            .await?;
                            return Ok(CheckoutRefOutcome::Outcome(rebased));
                        }
                        RemoteDivergence::DropLocal => {
                            // Recreate the tracking branch (local commits
                            // are dropped).
                            spec.new_branch = Some(local_name.clone());
                            spec.overwrite = true;
                            label = local_name.clone();
                            let drop_target = target.clone();
                            let run_opts = RunOptions::default();
                            let outcome = with_smart_operation(
                                exec,
                                root,
                                options.smart_policy,
                                |force| {
                                    let local_name = local_name.clone();
                                    let drop_target = drop_target.clone();
                                    let run_opts = run_opts.clone();
                                    async move {
                                        let drop_spec = CheckoutSpec {
                                            force,
                                            overwrite: true,
                                            new_branch: Some(local_name),
                                            ..Default::default()
                                        };
                                        git_checkout(
                                            exec,
                                            root,
                                            &drop_target,
                                            &drop_spec,
                                            &run_opts,
                                        )
                                        .await
                                    }
                                },
                                &mut StashSaver::new(true),
                            )
                            .await?;
                            record_checkout(store, root, &label).await;
                            return Ok(CheckoutRefOutcome::Outcome(outcome));
                        }
                    }
                } else {
                    // The local branch is behind: fast-forward it to the
                    // remote and check it out.
                    let _ = exec
                        .run_with(
                            Some(root),
                            &["branch", "-f", "--", &local_name, name],
                            crate::exec::ExecOptions {
                                quiet: true,
                                allow_failure: true,
                                ..Default::default()
                            },
                        )
                        .await;
                    target = local_name.clone();
                    label = local_name;
                }
            }
            _ => {
                target = local_name.clone();
                label = local_name;
            }
        }
    }
    // A branch checked out in another worktree needs an explicit decision.
    if spec.new_branch.is_none() {
        if let WorktreeConflict::Conflict { path } =
            check_worktree_conflict(exec, root, &target).await?
        {
            if !options.ignore_other_worktrees {
                return Ok(CheckoutRefOutcome::WorktreeConflict { path });
            }
            spec.ignore_other_worktrees = true;
        }
    }
    let mut saver = StashSaver::new(true);
    let checkout_target = target.clone();
    let run_opts = RunOptions::default();
    let base_spec = spec.clone();
    let outcome = with_smart_operation(
        exec,
        root,
        options.smart_policy,
        |force| {
            let run_opts = run_opts.clone();
            let checkout_target = checkout_target.clone();
            let base_spec = base_spec.clone();
            async move {
                let mut run_spec = base_spec;
                run_spec.force = force;
                git_checkout(exec, root, &checkout_target, &run_spec, &run_opts).await
            }
        },
        &mut saver,
    )
    .await?;
    record_checkout(store, root, &label).await;
    Ok(CheckoutRefOutcome::Outcome(outcome))
}

/// Options of [`create_branch`] (the New Branch dialog).
pub struct CreateBranchOptions<'a> {
    pub name: &'a str,
    /// Start point (a branch / remote branch / tag); `None` = HEAD.
    pub from: Option<&'a str>,
    /// Check the new branch out (`false`: just `git branch`).
    pub checkout: bool,
    /// `git branch -f` / `checkout -B`.
    pub overwrite: bool,
    /// Track the start point when it is a remote branch.
    pub track: bool,
    pub smart_policy: SmartPolicy,
}

/// Creates a branch (and optionally checks it out), validating the name
/// like GitNewBranchDialog.
pub async fn create_branch(
    exec: &GitExecutor,
    root: &Path,
    options: &CreateBranchOptions<'_>,
    store: Option<&Store>,
) -> Result<OperationOutcome, CoreError> {
    git_args::positional(options.name)?;
    if let Some(from) = options.from {
        git_args::positional(from)?;
    }
    let refs = list_refs(exec, root, &Default::default()).await?;
    validate_new_branch(&refs, options.name, options.overwrite)
        .map_err(|e| CoreError::Invalid(e))?;
    let from = options.from.unwrap_or("HEAD");
    if !options.checkout {
        let mut args: Vec<&str> = vec!["branch"];
        if options.overwrite {
            args.push("-f");
        }
        args.push("--");
        args.push(options.name);
        args.push(from);
        exec.run(Some(root), &args).await?;
        return Ok(OperationOutcome::success());
    }
    let reference_is_remote = refs
        .iter()
        .any(|r| r.ref_type == RefType::Remote && r.name == from);
    let mut saver = StashSaver::new(true);
    let name = options.name.to_string();
    let track = if reference_is_remote && options.track {
        None
    } else {
        Some(false)
    };
    let run_opts = RunOptions::default();
    let overwrite = options.overwrite;
    let outcome = with_smart_operation(
        exec,
        root,
        options.smart_policy,
        |force| {
            let name = name.clone();
            let run_opts = run_opts.clone();
            async move {
                let spec = CheckoutSpec {
                    force,
                    new_branch: Some(name),
                    overwrite,
                    track,
                    ..Default::default()
                };
                git_checkout(exec, root, from, &spec, &run_opts).await
            }
        },
        &mut saver,
    )
    .await?;
    record_checkout(store, root, options.name).await;
    Ok(outcome)
}

/// "Checkout and Rebase onto": a remote ref gets a local branch first.
pub async fn checkout_and_rebase(
    exec: &GitExecutor,
    root: &Path,
    name: &str,
    kind: BranchRefKind,
    saver: &mut dyn engine::ChangesSaver,
) -> Result<OperationOutcome, CoreError> {
    git_args::positional(name)?;
    let current = current_branch(exec, root).await.ok_or_else(|| {
        CoreError::Invalid("Rebase is not possible in the detached HEAD state".into())
    })?;
    let mut branch = name.to_string();
    if kind == BranchRefKind::Remote {
        let refs = list_refs(exec, root, &Default::default()).await?;
        let reference = refs
            .iter()
            .find(|r| r.ref_type == RefType::Remote && r.name == name);
        if let Some(reference) = reference {
            let remote = reference.remote.clone().unwrap_or_default();
            branch = name[remote.len() + 1..].to_string();
            git_args::positional(&branch)?;
            let local_exists = refs
                .iter()
                .any(|r| r.ref_type == RefType::Local && r.name == branch);
            if !local_exists {
                exec.run(Some(root), &["branch", "--track", "--", &branch, name])
                    .await?;
            }
        }
    }
    // git checkout <branch> && git rebase <current>
    let checkout = run_conflict_aware(
        exec,
        root,
        &["checkout", &branch, "--"],
        &RunOptions::default(),
    )
    .await?;
    if !checkout.is_success() {
        return Ok(checkout);
    }
    history::rebase_branch(
        exec,
        root,
        &current,
        &history::RebaseBranchOptions::default(),
        saver,
    )
    .await
}

/// "Checkout and Update": check the branch out, then update it.
pub async fn checkout_and_update(
    exec: &GitExecutor,
    root: &Path,
    name: &str,
    kind: BranchRefKind,
    method: UpdateMethodChoice,
    store: Option<&Store>,
) -> Result<update::RootUpdateResult, CoreError> {
    let outcome = checkout_ref(
        exec,
        root,
        name,
        kind,
        &CheckoutRefOptions {
            divergence: Some(RemoteDivergence::DropLocal),
            ..Default::default()
        },
        store,
    )
    .await?;
    if let CheckoutRefOutcome::Outcome(outcome) = &outcome {
        if !outcome.is_success() {
            return Err(CoreError::Other(outcome.output().to_string()));
        }
    }
    let mut results = update::update_project(
        exec,
        &[root.to_path_buf()],
        method,
        CleanWorkingTreePolicy::Stash,
        None,
    )
    .await?;
    Ok(results.remove(0))
}

/// "Rebase `<current>` onto `<ref>`".
pub async fn rebase_current_onto(
    exec: &GitExecutor,
    root: &Path,
    name: &str,
    saver: &mut dyn engine::ChangesSaver,
) -> Result<OperationOutcome, CoreError> {
    if current_branch(exec, root).await.is_none() {
        return Err(CoreError::Invalid(
            "Rebase is not possible in the detached HEAD state".into(),
        ));
    }
    history::rebase_branch(
        exec,
        root,
        name,
        &history::RebaseBranchOptions::default(),
        saver,
    )
    .await
}

/// "Merge `<ref>` into `<current>`".
pub async fn merge_into_current(
    exec: &GitExecutor,
    root: &Path,
    name: &str,
    saver: &mut dyn engine::ChangesSaver,
) -> Result<OperationOutcome, CoreError> {
    history::merge_branch(
        exec,
        root,
        name,
        &history::MergeBranchOptions::default(),
        saver,
    )
    .await
}

/// "Pull into `<current>` Using Rebase/Merge" on a remote branch.
pub async fn pull_into(
    exec: &GitExecutor,
    root: &Path,
    remote_branch: &str,
    use_rebase: bool,
) -> Result<remote::PullResult, CoreError> {
    let remotes = remote::list_remotes(exec, root).await?;
    let names: Vec<String> = remotes.iter().map(|r| r.name.clone()).collect();
    let Some(remote) = remote::remote_of(&names, remote_branch) else {
        return Err(CoreError::Invalid(format!(
            "{remote_branch} is not a remote branch"
        )));
    };
    let branch = remote_branch[remote.len() + 1..].to_string();
    remote::pull(
        exec,
        root,
        &remote,
        &branch,
        &remote::PullOptions {
            rebase: use_rebase,
            ..Default::default()
        },
        &RunOptions::default(),
    )
    .await
}

/// "Push…" of one branch: pushes to its upstream (or the default remote),
/// reporting the structured outcome for the Push Rejected flow.
pub async fn push_branch(
    exec: &GitExecutor,
    root: &Path,
    branch: &str,
    opts: &RunOptions,
) -> Result<remote::PushOutcome, CoreError> {
    let plan = remote::build_push_plan(exec, root, Some(branch), None).await?;
    remote::push(
        exec,
        root,
        &PushSpec {
            remote: plan.remote.clone(),
            source: plan.source.clone(),
            target: plan.target.clone(),
            set_upstream: !plan.has_upstream,
            ..Default::default()
        },
        opts,
    )
    .await
}

/// Result of [`update_branch`] for a non-current branch.
#[derive(Debug, Clone)]
pub enum UpdateBranchOutcome {
    /// The fetch fast-forwarded the branch.
    Success,
    /// The branch has diverged from its upstream and cannot be
    /// fast-forwarded: check it out and update it.
    Diverged,
    Failed(String),
}

/// Update a branch: the current one with Update Project, others by
/// fetching `remote branch:local` (fast-forward).
pub async fn update_branch(
    exec: &GitExecutor,
    root: &Path,
    name: &str,
    method: UpdateMethodChoice,
) -> Result<UpdateBranchOutcome, CoreError> {
    git_args::positional(name)?;
    if Some(name.to_string()) == current_branch(exec, root).await {
        let mut results = update::update_project(
            exec,
            &[root.to_path_buf()],
            method,
            CleanWorkingTreePolicy::Stash,
            None,
        )
        .await?;
        let result = results.remove(0);
        return Ok(match &result.result.outcome {
            update::UpdateOutcome::Operation(op) if op.is_success() => UpdateBranchOutcome::Success,
            update::UpdateOutcome::Operation(OperationOutcome::Error { output, error }) => {
                let msg = if error.message.trim().is_empty() {
                    output.trim().to_string()
                } else {
                    error.message.trim().to_string()
                };
                UpdateBranchOutcome::Failed(msg)
            }
            update::UpdateOutcome::Operation(OperationOutcome::Conflicts { .. }) => {
                UpdateBranchOutcome::Failed("The operation stopped with conflicts".into())
            }
            update::UpdateOutcome::Skipped { reason } => {
                UpdateBranchOutcome::Failed(reason.clone())
            }
            other => UpdateBranchOutcome::Failed(other.output().to_string()),
        });
    }
    let refs = list_refs(exec, root, &Default::default()).await?;
    let reference = refs
        .iter()
        .find(|r| r.ref_type == RefType::Local && r.name == name)
        .ok_or_else(|| CoreError::NotFound(format!("Branch {name} not found")))?;
    let upstream = reference.upstream.clone().ok_or_else(|| {
        CoreError::Invalid(format!("Tracked branch is not configured for {name}"))
    })?;
    let remotes = remote::list_remotes(exec, root).await?;
    let names: Vec<String> = remotes.iter().map(|r| r.name.clone()).collect();
    let Some(remote) = remote::remote_of(&names, &upstream) else {
        return Err(CoreError::Invalid(format!(
            "Tracked branch is not configured for {name}"
        )));
    };
    let remote_branch = upstream[remote.len() + 1..].to_string();
    git_args::remote(&remote)?;
    git_args::positional(&remote_branch)?;
    let refspec = format!("refs/heads/{remote_branch}:refs/heads/{name}");
    let tracking_refspec =
        format!("+refs/heads/{remote_branch}:refs/remotes/{remote}/{remote_branch}");
    let out = exec
        .run_with(
            Some(root),
            &[
                "fetch",
                "--progress",
                "--",
                &remote,
                &refspec,
                &tracking_refspec,
            ],
            crate::exec::ExecOptions {
                allow_failure: true,
                ..Default::default()
            },
        )
        .await?;
    if out.exit_code == 0 {
        return Ok(UpdateBranchOutcome::Success);
    }
    let stderr = out.stderr;
    if stderr.contains("non-fast-forward") || stderr.contains("rejected") {
        Ok(UpdateBranchOutcome::Diverged)
    } else {
        Ok(UpdateBranchOutcome::Failed(stderr.trim().to_string()))
    }
}

/// Renames a local branch (validated first).
pub async fn rename_branch(
    exec: &GitExecutor,
    root: &Path,
    old_name: &str,
    new_name: &str,
) -> Result<(), CoreError> {
    git_args::positional(old_name)?;
    git_args::positional(new_name)?;
    if old_name != new_name {
        let refs = list_refs(exec, root, &Default::default()).await?;
        validate_new_branch(&refs, new_name, false).map_err(CoreError::Invalid)?;
    }
    exec.run(Some(root), &["branch", "-m", "--", old_name, new_name])
        .await?;
    Ok(())
}

/// Result of [`delete_branch`] on a local branch that is not fully merged.
#[derive(Debug, Clone)]
pub enum DeleteBranchOutcome {
    Deleted,
    /// `git branch -d` refused: these local commits would be lost; the
    /// host shows the "Branch Was Not Fully Merged" dialog and can retry
    /// with `force`.
    NotFullyMerged {
        commits: Vec<engine::UnmergedCommit>,
    },
    Failed(String),
}

/// Deletes a local branch (`-d`, or `-D` with `force`), a remote branch
/// (`push remote --delete`), or a tag.
pub async fn delete_branch(
    exec: &GitExecutor,
    root: &Path,
    name: &str,
    kind: BranchRefKind,
    force: bool,
) -> Result<DeleteBranchOutcome, CoreError> {
    git_args::positional(name)?;
    match kind {
        BranchRefKind::Remote => {
            let remotes = remote::list_remotes(exec, root).await?;
            let names: Vec<String> = remotes.iter().map(|r| r.name.clone()).collect();
            let Some(remote) = remote::remote_of(&names, name) else {
                return Err(CoreError::Invalid(format!("{name} is not a remote branch")));
            };
            git_args::remote(&remote)?;
            let branch = name[remote.len() + 1..].to_string();
            git_args::positional(&branch)?;
            let out = exec
                .run_with(
                    Some(root),
                    &["push", "--progress", "--delete", "--", &remote, &branch],
                    crate::exec::ExecOptions {
                        allow_failure: true,
                        ..Default::default()
                    },
                )
                .await?;
            if out.exit_code == 0 {
                Ok(DeleteBranchOutcome::Deleted)
            } else {
                Ok(DeleteBranchOutcome::Failed(out.stderr.trim().to_string()))
            }
        }
        BranchRefKind::Tag => {
            let out = exec
                .run_with(
                    Some(root),
                    &["tag", "-d", "--", name],
                    crate::exec::ExecOptions {
                        allow_failure: true,
                        ..Default::default()
                    },
                )
                .await?;
            if out.exit_code == 0 {
                Ok(DeleteBranchOutcome::Deleted)
            } else {
                Ok(DeleteBranchOutcome::Failed(out.stderr.trim().to_string()))
            }
        }
        BranchRefKind::Local => {
            let current = current_branch(exec, root).await;
            if current.as_deref() == Some(name) {
                return Err(CoreError::Invalid(format!(
                    "Cannot delete the current branch {name}"
                )));
            }
            let flag = if force { "-D" } else { "-d" };
            let out = exec
                .run_with(
                    Some(root),
                    &["branch", flag, "--", name],
                    crate::exec::ExecOptions {
                        allow_failure: true,
                        ..Default::default()
                    },
                )
                .await?;
            if out.exit_code == 0 {
                return Ok(DeleteBranchOutcome::Deleted);
            }
            if out.stderr.contains("not fully merged") && !force {
                // List the commits that would be lost (the dialog list).
                let base = current.unwrap_or_else(|| "HEAD".to_string());
                let commits = engine::commits_not_merged(exec, root, &base, name, 200).await?;
                return Ok(DeleteBranchOutcome::NotFullyMerged { commits });
            }
            Ok(DeleteBranchOutcome::Failed(out.stderr.trim().to_string()))
        }
    }
}

/// Sets the tracked branch of a local branch to an explicit upstream ref.
pub async fn track_remote(
    exec: &GitExecutor,
    root: &Path,
    branch: &str,
    remote_branch: &str,
) -> Result<(), CoreError> {
    git_args::positional(branch)?;
    git_args::positional(remote_branch)?;
    exec.run(Some(root), &["branch", "-u", remote_branch, "--", branch])
        .await?;
    Ok(())
}

// ------------------------------------------------------------------ tag actions

/// Checks out a tag (detached HEAD).
pub async fn checkout_tag(
    exec: &GitExecutor,
    root: &Path,
    name: &str,
    policy: SmartPolicy,
    saver: &mut dyn engine::ChangesSaver,
) -> Result<OperationOutcome, CoreError> {
    git_args::positional(name)?;
    let reference = format!("refs/tags/{name}");
    history::checkout_revision(exec, root, &reference, policy, saver).await
}

/// Merges a tag into the current branch.
pub async fn merge_tag(
    exec: &GitExecutor,
    root: &Path,
    name: &str,
    saver: &mut dyn engine::ChangesSaver,
) -> Result<OperationOutcome, CoreError> {
    git_args::positional(name)?;
    let reference = format!("refs/tags/{name}");
    history::merge_branch(
        exec,
        root,
        &reference,
        &history::MergeBranchOptions::default(),
        saver,
    )
    .await
}

/// Pushes a tag to `remote`.
pub async fn push_tag(
    exec: &GitExecutor,
    root: &Path,
    name: &str,
    remote: &str,
    opts: &RunOptions,
) -> Result<remote::PushOutcome, CoreError> {
    git_args::positional(name)?;
    git_args::remote(remote)?;
    let reference = format!("refs/tags/{name}");
    // `git push remote <tag>` does not use --porcelain refspec output for
    // tags; run it directly and wrap the result.
    let out = exec
        .run_with(
            Some(root),
            &["push", "--progress", "--", remote, &reference],
            crate::exec::ExecOptions {
                allow_failure: true,
                env: opts.env.clone(),
                cancel: opts.cancel.clone(),
                ..Default::default()
            },
        )
        .await?;
    let output = format!("{}\n{}", out.stdout_utf8(), out.stderr);
    let output = output.trim().to_string();
    Ok(remote::PushOutcome {
        status: if out.exit_code == 0 {
            remote::PushStatus::Success
        } else {
            remote::PushStatus::Failed
        },
        needs_update: false,
        refs: Vec::new(),
        output: output.clone(),
        error: if out.exit_code == 0 {
            None
        } else {
            Some(crate::error::GitError {
                repo_root: Some(root.to_string_lossy().into_owned()),
                args: vec!["push".into(), remote.into(), reference],
                exit_code: Some(out.exit_code),
                stdout: out.stdout_utf8(),
                stderr: out.stderr.clone(),
                message: output,
            })
        },
    })
}

/// Deletes a tag locally, optionally on every remote as well.
pub async fn delete_tag(
    exec: &GitExecutor,
    root: &Path,
    name: &str,
    delete_on_remotes: &[String],
) -> Result<(), CoreError> {
    git_args::positional(name)?;
    for remote in delete_on_remotes {
        git_args::remote(remote)?;
    }
    exec.run(Some(root), &["tag", "-d", "--", name]).await?;
    for remote in delete_on_remotes {
        let reference = format!("refs/tags/{name}");
        let out = exec
            .run_with(
                Some(root),
                &["push", "--delete", "--", remote, &reference],
                crate::exec::ExecOptions {
                    allow_failure: true,
                    ..Default::default()
                },
            )
            .await?;
        // "remote ref does not exist" is fine — the tag was already gone.
        if out.exit_code != 0 && !out.stderr.contains("remote ref does not exist") {
            return Err(CoreError::Other(out.stderr.trim().to_string()));
        }
    }
    Ok(())
}

/// "Checkout Tag or Revision…": verifies the revision resolves to a commit
/// and checks it out.
pub async fn checkout_tag_or_revision(
    exec: &GitExecutor,
    root: &Path,
    revision: &str,
    policy: SmartPolicy,
    saver: &mut dyn engine::ChangesSaver,
) -> Result<Option<OperationOutcome>, CoreError> {
    git_args::positional(revision)?;
    if rev_parse(exec, root, revision).await.is_none() {
        return Ok(None);
    }
    Ok(Some(
        history::checkout_revision(exec, root, revision, policy, saver).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::remote::FetchRemote;
    use crate::ops::test_support::*;

    fn labels(items: &[ActionItem]) -> Vec<String> {
        items
            .iter()
            .map(|i| {
                if i.separator == Some(true) {
                    "—".to_string()
                } else {
                    i.label.clone()
                }
            })
            .collect()
    }

    #[test]
    fn shortcuts_use_intellij_symbols_on_macos() {
        assert_eq!(shortcut("Ctrl+T", true), "⌘T");
        assert_eq!(shortcut("Ctrl+Shift+K", true), "⇧⌘K");
        assert_eq!(shortcut("Ctrl+Alt+N", true), "⌥⌘N");
        assert_eq!(shortcut("Ctrl+Shift+K", false), "Ctrl+Shift+K");
    }

    #[test]
    fn top_actions_as_in_the_branches_popup() {
        assert_eq!(
            labels(&top_action_model(true)),
            vec![
                "Update Project…",
                "Commit…",
                "Push…",
                "—",
                "New Branch…",
                "Checkout Tag or Revision…"
            ]
        );
        assert_eq!(
            labels(&ongoing_actions(OngoingOperation::Rebase)),
            vec!["Abort Rebase", "Continue Rebase", "Skip Commit"]
        );
        assert_eq!(
            top_action_model(false)[0].shortcut.as_deref(),
            Some("Ctrl+T")
        );
    }

    #[test]
    fn local_branch_submenu_matches_intellij() {
        let items = ref_action_model(&RefMenuContext {
            name: "dev".into(),
            kind: BranchRefKind::Local,
            upstream: Some("origin/dev".into()),
            current_branch: Some("main".into()),
            mac: true,
            ..Default::default()
        });
        assert_eq!(
            labels(&items),
            vec![
                "Checkout",
                "New Branch from 'dev'…",
                "Checkout and Rebase onto 'main'",
                "Checkout and Update",
                "New Worktree from 'dev'…",
                "—",
                "Compare with 'main'",
                "Show Diff with Working Tree",
                "—",
                "Rebase 'main' onto 'dev'",
                "Merge 'dev' into 'main'",
                "—",
                "Update",
                "Push…",
                "Tracked Branch 'origin/dev'…",
                "—",
                "Rename…",
                "Delete",
            ]
        );
        let push = items.iter().find(|i| i.label == "Push…").unwrap();
        assert_eq!(push.shortcut.as_deref(), Some("⇧⌘K"));
        let worktree = items
            .iter()
            .find(|i| i.label == "New Worktree from 'dev'…")
            .unwrap();
        assert_eq!(worktree.action.as_deref(), Some(NEW_WORKTREE));
    }

    #[test]
    fn current_remote_and_tag_submenus() {
        assert_eq!(
            labels(&ref_action_model(&RefMenuContext {
                name: "main".into(),
                kind: BranchRefKind::Local,
                current: true,
                current_branch: Some("main".into()),
                ..Default::default()
            })),
            vec![
                "New Branch from 'main'…",
                "—",
                "Show Diff with Working Tree",
                "—",
                "Update",
                "Push…",
                "Set Tracked Branch…",
                "—",
                "Rename…",
            ]
        );
        let remote = labels(&ref_action_model(&RefMenuContext {
            name: "origin/x".into(),
            kind: BranchRefKind::Remote,
            current_branch: Some("main".into()),
            ..Default::default()
        }));
        assert!(remote.contains(&"Pull into 'main' Using Rebase".to_string()));
        assert!(remote.contains(&"Pull into 'main' Using Merge".to_string()));
        assert!(!remote.contains(&"Rename…".to_string()));
        assert!(remote.contains(&"Delete".to_string()));
        let tag = ref_action_model(&RefMenuContext {
            name: "v1".into(),
            kind: BranchRefKind::Tag,
            current_branch: Some("main".into()),
            ..Default::default()
        });
        assert!(labels(&tag).contains(&"Push Tag".to_string()));
        assert_eq!(tag[0].action.as_deref(), Some("ideagittool.tag.checkout"));
        // A branch checked out in another worktree; synchronous control
        // hides worktree actions.
        let other = ref_action_model(&RefMenuContext {
            name: "dev".into(),
            kind: BranchRefKind::Local,
            current_branch: Some("main".into()),
            other_worktree: true,
            ..Default::default()
        });
        assert_eq!(other[1].action.as_deref(), Some(OPEN_WORKTREE));
        let sync_items = labels(&ref_action_model(&RefMenuContext {
            name: "dev".into(),
            kind: BranchRefKind::Local,
            current_branch: Some("main".into()),
            sync: true,
            ..Default::default()
        }));
        assert!(!sync_items.iter().any(|l| l.contains("Worktree")));
    }

    #[tokio::test]
    async fn branch_crud_and_menus_over_a_real_repo() {
        let (dir, exec) = make_repo("crud", &["a"]).await;
        let root = dir.path();

        // Create + checkout a new branch from a start point.
        let outcome = create_branch(
            &exec,
            root,
            &CreateBranchOptions {
                name: "feature",
                from: Some("HEAD"),
                checkout: true,
                overwrite: false,
                track: false,
                smart_policy: SmartPolicy::Smart,
            },
            None,
        )
        .await
        .unwrap();
        assert!(outcome.is_success(), "{}", outcome.output());
        assert_eq!(
            current_branch(&exec, root).await.as_deref(),
            Some("feature")
        );

        // Validation catches duplicates.
        let err = create_branch(
            &exec,
            root,
            &CreateBranchOptions {
                name: "feature",
                from: None,
                checkout: false,
                overwrite: false,
                track: false,
                smart_policy: SmartPolicy::Smart,
            },
            None,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("already exists"));

        // The local ref menu shows the current branch items.
        let items = ref_actions(&exec, root, "feature", BranchRefKind::Local, false, true)
            .await
            .unwrap();
        assert_eq!(items[0].label, "New Branch from 'feature'…");
        assert!(!labels(&items).contains(&"Delete".to_string()));

        // Rename, then track a remote branch of a bare remote.
        rename_branch(&exec, root, "feature", "feature2")
            .await
            .unwrap();
        let outcome = checkout_ref(
            &exec,
            root,
            "master",
            BranchRefKind::Local,
            &CheckoutRefOptions::default(),
            None,
        )
        .await
        .unwrap();
        assert!(matches!(outcome, CheckoutRefOutcome::Outcome(ref o) if o.is_success()));
        rename_branch(&exec, root, "feature2", "feature")
            .await
            .unwrap();

        let bare = TempDir::new("crud-bare");
        exec.run(
            Some(bare.path()),
            &["init", "-q", "--bare", "-b", "master", "."],
        )
        .await
        .unwrap();
        exec.run(
            Some(root),
            &["remote", "add", "origin", &bare.path().to_string_lossy()],
        )
        .await
        .unwrap();
        remote::push(
            &exec,
            root,
            &PushSpec {
                remote: "origin".into(),
                source: "master".into(),
                target: "master".into(),
                set_upstream: true,
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        remote::fetch(
            &exec,
            root,
            &FetchRemote::One("origin".into()),
            false,
            &RunOptions::default(),
        )
        .await
        .unwrap();
        track_remote(&exec, root, "feature", "origin/master")
            .await
            .unwrap();
        assert_eq!(
            config(&exec, root, "branch.feature.remote")
                .await
                .as_deref(),
            Some("origin")
        );

        // A diverged non-current branch: topic has a commit master lacks
        // and tracks origin/master, so neither the fast-forward fetch nor
        // `branch -d` can go through.
        sh(&exec, root, &["checkout", "-q", "-b", "topic"]).await;
        commit_file(&exec, root, "t", "on topic").await;
        sh(&exec, root, &["checkout", "-q", "master"]).await;
        sh(
            &exec,
            root,
            &["branch", "--set-upstream-to=origin/master", "topic"],
        )
        .await;
        let diverged = update_branch(&exec, root, "topic", UpdateMethodChoice::Merge)
            .await
            .unwrap();
        assert!(
            matches!(diverged, UpdateBranchOutcome::Diverged),
            "{diverged:?}"
        );

        // Delete: current branch refused, unmerged branch lists commits,
        // force deletes.
        assert!(
            delete_branch(&exec, root, "master", BranchRefKind::Local, false)
                .await
                .is_err()
        );
        match delete_branch(&exec, root, "topic", BranchRefKind::Local, false)
            .await
            .unwrap()
        {
            DeleteBranchOutcome::NotFullyMerged { commits } => {
                assert_eq!(commits.len(), 1);
                assert_eq!(commits[0].subject, "on topic");
            }
            other => panic!("expected NotFullyMerged, got {other:?}"),
        }
        let forced = delete_branch(&exec, root, "topic", BranchRefKind::Local, true)
            .await
            .unwrap();
        assert!(matches!(forced, DeleteBranchOutcome::Deleted));
        assert!(!sh(&exec, root, &["branch", "--list", "topic"])
            .await
            .contains("topic"));
    }

    #[tokio::test]
    async fn remote_branch_checkout_and_tag_actions() {
        let (dir, exec) = make_repo("remote", &["a"]).await;
        let root = dir.path();
        let bare = TempDir::new("remote-bare");
        exec.run(
            Some(bare.path()),
            &["init", "-q", "--bare", "-b", "master", "."],
        )
        .await
        .unwrap();
        exec.run(
            Some(root),
            &["remote", "add", "origin", &bare.path().to_string_lossy()],
        )
        .await
        .unwrap();
        commit_file(&exec, root, "base", "base").await;
        remote::push(
            &exec,
            root,
            &PushSpec {
                remote: "origin".into(),
                source: "master".into(),
                target: "master".into(),
                set_upstream: true,
                ..Default::default()
            },
            &RunOptions::default(),
        )
        .await
        .unwrap();
        remote::fetch(
            &exec,
            root,
            &FetchRemote::One("origin".into()),
            false,
            &RunOptions::default(),
        )
        .await
        .unwrap();
        sh(&exec, root, &["checkout", "-qb", "other"]).await;
        commit_file(&exec, root, "other", "other commit").await;
        sh(&exec, root, &["checkout", "-q", "master"]).await;

        // Checking out origin/master creates the tracking local branch.
        let outcome = checkout_ref(
            &exec,
            root,
            "origin/master",
            BranchRefKind::Remote,
            &CheckoutRefOptions::default(),
            None,
        )
        .await
        .unwrap();
        assert!(matches!(outcome, CheckoutRefOutcome::Outcome(ref o) if o.is_success()));
        assert_eq!(current_branch(&exec, root).await.as_deref(), Some("master"));

        // A tag: checkout (detached), merge back, push, delete.
        history::create_tag(&exec, root, "v1", None, None, false)
            .await
            .unwrap();
        let mut saver = StashSaver::new(true);
        let outcome = checkout_tag(&exec, root, "v1", SmartPolicy::Smart, &mut saver)
            .await
            .unwrap();
        assert!(outcome.is_success(), "{}", outcome.output());
        assert_eq!(
            sh(&exec, root, &["rev-parse", "--abbrev-ref", "HEAD"]).await,
            "HEAD"
        );
        sh(&exec, root, &["checkout", "-q", "master"]).await;

        let push_outcome = push_tag(&exec, root, "v1", "origin", &RunOptions::default())
            .await
            .unwrap();
        assert!(push_outcome.is_ok(), "{}", push_outcome.output);
        // The bare remote now has the tag; deleting removes both sides.
        let bare_list = sh(&exec, bare.path(), &["tag", "-l"]).await;
        assert!(bare_list.contains("v1"));
        delete_tag(&exec, root, "v1", &["origin".to_string()])
            .await
            .unwrap();
        assert_eq!(sh(&exec, root, &["tag", "-l"]).await, "");
        assert_eq!(sh(&exec, bare.path(), &["tag", "-l"]).await, "");

        // Checkout Tag or Revision with an invalid revision returns None.
        let none =
            checkout_tag_or_revision(&exec, root, "no-such-ref", SmartPolicy::Smart, &mut saver)
                .await
                .unwrap();
        assert!(none.is_none());
        let some = checkout_tag_or_revision(&exec, root, "HEAD~1", SmartPolicy::Smart, &mut saver)
            .await
            .unwrap();
        assert!(some.map(|o| o.is_success()).unwrap_or(false));
        sh(&exec, root, &["checkout", "-q", "master"]).await;
    }

    #[tokio::test]
    async fn common_branch_checkout_in_two_repositories_and_failed_checkout_preserves_state() {
        let (a, exec) = make_repo("sync-a", &["a"]).await;
        let (b, _) = make_repo("sync-b", &["a"]).await;
        for root in [a.path(), b.path()] {
            sh(&exec, root, &["branch", "dev"]).await;
            let outcome = checkout_ref(
                &exec,
                root,
                "dev",
                BranchRefKind::Local,
                &CheckoutRefOptions::default(),
                None,
            )
            .await
            .unwrap();
            assert!(matches!(outcome, CheckoutRefOutcome::Outcome(ref o) if o.is_success()));
            assert_eq!(current_branch(&exec, root).await.as_deref(), Some("dev"));
        }
        let before_a = sh(&exec, a.path(), &["rev-parse", "HEAD"]).await;
        let before_b = sh(&exec, b.path(), &["rev-parse", "HEAD"]).await;
        let failure = checkout_ref(
            &exec,
            b.path(),
            "missing-branch",
            BranchRefKind::Local,
            &CheckoutRefOptions::default(),
            None,
        )
        .await;
        assert!(!matches!(failure, Ok(CheckoutRefOutcome::Outcome(ref o)) if o.is_success()));
        assert_eq!(
            current_branch(&exec, a.path()).await.as_deref(),
            Some("dev")
        );
        assert_eq!(
            current_branch(&exec, b.path()).await.as_deref(),
            Some("dev")
        );
        assert_eq!(sh(&exec, a.path(), &["rev-parse", "HEAD"]).await, before_a);
        assert_eq!(sh(&exec, b.path(), &["rev-parse", "HEAD"]).await, before_b);
    }

    #[tokio::test]
    async fn branches_state_recent_and_common_refs() {
        let store = Store::open_in_memory().unwrap();
        let (dir, exec) = make_repo("state", &["a"]).await;
        let root = dir.path();
        sh(&exec, root, &["branch", "dev"]).await;
        sh(&exec, root, &["checkout", "-q", "dev"]).await;
        sh(&exec, root, &["checkout", "-q", "master"]).await;
        // A persisted checkout lands in the recent list.
        record_checkout(Some(&store), root, "dev").await;

        let repo = crate::repo::Repository::new(
            exec.clone(),
            root.to_path_buf(),
            root.join(".git"),
            root.join(".git"),
        );
        repo.refresh().await.unwrap();
        let settings = BranchesSettings {
            group_by_directory: true,
            group_by_repository: true,
            show_recent: true,
            show_tags: true,
            search_actions: true,
            sync_control: true,
        };
        let repo = std::sync::Arc::new(repo);
        let state = branches_state(
            &exec,
            &[repo.clone()],
            settings.clone(),
            Some(&store),
            false,
        )
        .await
        .unwrap();
        assert_eq!(state.repos.len(), 1);
        assert!(!state.sync, "a single repository is never sync");
        assert_eq!(state.repos[0].branch.as_deref(), Some("master"));
        assert_eq!(state.repos[0].recent, vec!["dev".to_string()]);
        let names: Vec<&str> = state.repos[0]
            .refs
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert!(names.contains(&"master") && names.contains(&"dev"));

        // A second, identical repository turns sync on and intersects the
        // common branches.
        let dir2 = TempDir::new("state-2");
        init_repo(&exec, dir2.path()).await;
        commit_file(&exec, dir2.path(), "a", "commit a").await;
        sh(&exec, dir2.path(), &["branch", "dev"]).await;
        let repo2 = crate::repo::Repository::new(
            exec.clone(),
            dir2.path().to_path_buf(),
            dir2.path().join(".git"),
            dir2.path().join(".git"),
        );
        repo2.refresh().await.unwrap();
        let state = branches_state(
            &exec,
            &[repo, std::sync::Arc::new(repo2)],
            BranchesSettings {
                sync_control: true,
                ..settings.clone()
            },
            None,
            true,
        )
        .await
        .unwrap();
        assert!(state.sync);
        let common: Vec<&str> = state.common.iter().map(|r| r.name.as_str()).collect();
        assert!(common.contains(&"master"), "{common:?}");
        assert!(common.contains(&"dev"), "{common:?}");
        assert!(state.mac);
        assert!(!state.fetching);
    }

    #[tokio::test]
    async fn push_branch_reports_rejected_and_pull_into_uses_rebase() {
        let (bare, a, b, exec) = (
            TempDir::new("pb-bare"),
            TempDir::new("pb-a"),
            TempDir::new("pb-b"),
            test_executor(),
        );
        exec.run(
            Some(bare.path()),
            &["init", "-q", "--bare", "-b", "master", "."],
        )
        .await
        .unwrap();
        init_repo(&exec, a.path()).await;
        commit_file(&exec, a.path(), "base", "base").await;
        exec.run(
            Some(a.path()),
            &["remote", "add", "origin", &bare.path().to_string_lossy()],
        )
        .await
        .unwrap();
        sh(&exec, a.path(), &["push", "-q", "-u", "origin", "master"]).await;
        remote::clone_repo(
            &exec,
            &bare.path().to_string_lossy(),
            b.path(),
            None,
            &RunOptions::default(),
        )
        .await
        .unwrap();
        init_repo(&exec, b.path()).await;

        // b commits and pushes; a is rejected, then pulls with rebase.
        commit_file(&exec, b.path(), "x", "from b").await;
        sh(&exec, b.path(), &["push", "-q"]).await;
        commit_file(&exec, a.path(), "y", "from a").await;
        let out = push_branch(&exec, a.path(), "master", &RunOptions::default())
            .await
            .unwrap();
        assert_eq!(out.status, remote::PushStatus::Rejected);
        assert!(out.needs_update);
        // "Pull into 'master' Using Rebase" brings the remote in.
        let pull = pull_into(&exec, a.path(), "origin/master", true)
            .await
            .unwrap();
        assert!(pull.outcome.is_success(), "{}", pull.outcome.output());
        assert!(pull.commits >= 1);
    }

    #[tokio::test]
    async fn update_branch_fast_forwards_non_current_branch_and_reports_skipped_current() {
        let (bare, a, b, exec) = (
            TempDir::new("ub-bare"),
            TempDir::new("ub-a"),
            TempDir::new("ub-b"),
            test_executor(),
        );
        exec.run(
            Some(bare.path()),
            &["init", "-q", "--bare", "-b", "master", "."],
        )
        .await
        .unwrap();
        init_repo(&exec, a.path()).await;
        commit_file(&exec, a.path(), "base", "base").await;
        exec.run(
            Some(a.path()),
            &["remote", "add", "origin", &bare.path().to_string_lossy()],
        )
        .await
        .unwrap();
        sh(&exec, a.path(), &["push", "-q", "-u", "origin", "master"]).await;
        remote::clone_repo(
            &exec,
            &bare.path().to_string_lossy(),
            b.path(),
            None,
            &RunOptions::default(),
        )
        .await
        .unwrap();
        init_repo(&exec, b.path()).await;

        // `a` checks out an untracked feature branch, while `b` pushes a commit to `master`.
        sh(&exec, a.path(), &["checkout", "-q", "-b", "feature"]).await;
        commit_file(&exec, b.path(), "next", "from b").await;
        sh(&exec, b.path(), &["push", "-q", "origin", "master"]).await;
        let expected_master = sh(&exec, b.path(), &["rev-parse", "master"]).await;

        // Updating `master` while on `feature` fast-forwards both `master` and `origin/master`.
        let outcome = update_branch(&exec, a.path(), "master", UpdateMethodChoice::BranchDefault)
            .await
            .unwrap();
        assert!(
            matches!(outcome, UpdateBranchOutcome::Success),
            "{outcome:?}"
        );
        assert_eq!(
            sh(&exec, a.path(), &["rev-parse", "refs/heads/master"]).await,
            expected_master
        );
        assert_eq!(
            sh(
                &exec,
                a.path(),
                &["rev-parse", "refs/remotes/origin/master"]
            )
            .await,
            expected_master
        );
        assert_eq!(
            current_branch(&exec, a.path()).await.as_deref(),
            Some("feature")
        );

        // Updating the current branch with no tracked branch reports Failed rather than Success.
        let skipped = update_branch(
            &exec,
            a.path(),
            "feature",
            UpdateMethodChoice::BranchDefault,
        )
        .await
        .unwrap();
        assert!(
            matches!(skipped, UpdateBranchOutcome::Failed(ref msg) if msg.contains("no tracked branch")),
            "{skipped:?}"
        );
    }
}
